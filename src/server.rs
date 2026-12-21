//! The web server a web game is served from, inside its sandbox, to the browser beside it
//! ([`serve`]): the game's folder and nothing else, read-only, with the headers that make the page
//! cross-origin isolated — which threaded web games (Godot 4's, among others) need for
//! `SharedArrayBuffer`, and which a page opened from its file never gets.
//!
//! It answers what a browser loading a game asks, and no more: `GET` and `HEAD`, a whole file each
//! (no ranges), one request per connection, each on a thread of its own.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Serve the files under `root` to whoever connects to `listener`, for as long as the process
/// lives: each connection on a thread of its own, its request for `host` (the address the browser
/// was sent to) or refused.
pub(crate) fn serve(listener: TcpListener, root: &Path, host: &str) {
    let root: Arc<Path> = crate::canonical(root).into();
    let host: Arc<str> = host.into();
    for stream in listener.incoming().filter_map(Result::ok) {
        let (root, host) = (root.clone(), host.clone());
        std::thread::spawn(move || answer(stream, &root, &host));
    }
}

/// `name`, a file's name, as a URL's path spells it: every byte but a letter, a digit and `-._~`
/// percent-encoded.
pub(crate) fn encoded(name: &OsStr) -> String {
    name.as_bytes()
        .iter()
        .map(|&byte| match byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            true => char::from(byte).to_string(),
            false => format!("%{byte:02X}"),
        })
        .collect()
}

/// Answer the one request on `stream`; a browser that goes away mid-answer is let go.
fn answer(mut stream: TcpStream, root: &Path, host: &str) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let (answer, body) = match read_head(&mut stream) {
        Some(head) => (respond(&head, root, host), head.method != "HEAD"),
        None => (Answer::error(400, "Bad Request"), true),
    };
    let _ = answer.send(&mut stream, body);
}

/// What a request's head says: its method, its target, and the `Host` it's for.
struct Head {
    method: String,
    target: String,
    host: Option<String>,
}

/// The head of the request on `stream`, up to the blank line that ends it; none where it isn't an
/// HTTP/1 request's, is too long, or doesn't come.
fn read_head(stream: &mut impl Read) -> Option<Head> {
    let mut head = Vec::new();
    let mut chunk = [0u8; 2048];
    let end = loop {
        let read = stream.read(&mut chunk).ok().filter(|&read| read > 0)?;
        head.extend_from_slice(&chunk[..read]);
        if let Some(end) = head.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if head.len() > MAX_HEAD {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&head[..end]);
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target, version) = (first.next()?, first.next()?, first.next()?);
    if first.next().is_some() || !version.starts_with("HTTP/1.") {
        return None;
    }
    let host = lines.find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case("host").then(|| value.trim().to_string())
    });
    Some(Head { method: method.to_string(), target: target.to_string(), host })
}

/// The answer to a request: refused, where it isn't for `host`; 405, for a method other than `GET`
/// and `HEAD`; else the file its target names under `root` ([`resolve`]), or 404.
fn respond(head: &Head, root: &Path, host: &str) -> Answer {
    if head.host.as_deref() != Some(host) {
        return Answer::error(403, "Forbidden");
    }
    if !["GET", "HEAD"].contains(&head.method.as_str()) {
        let mut answer = Answer::error(405, "Method Not Allowed");
        answer.allow = true;
        return answer;
    }
    let file = resolve(root, &head.target).and_then(|path| {
        let file = std::fs::File::open(&path).ok()?;
        let length = file.metadata().ok()?.len();
        Some((file, length, content_type(&path)))
    });
    match file {
        Some((file, length, kind)) => {
            Answer { status: (200, "OK"), kind, length, body: Body::File(file), allow: false }
        }
        None => Answer::error(404, "Not Found"),
    }
}

/// The file a request's target names under `root`, where it's one to serve: the target's path —
/// its query and fragment dropped — percent-decoded, a folder's (`/` among them) being its
/// `index.html`. Not one any of whose names starts with a dot: `..` (so nothing above `root`), and
/// hidden files and folders (the itch app's `.itch`, with its receipt); nor one a link leads out
/// of `root` to, or into a hidden one; nor a folder, nor a target that isn't a path.
fn resolve(root: &Path, target: &str) -> Option<PathBuf> {
    let path = target.split(['?', '#']).next()?.strip_prefix('/')?;
    let decoded = percent_decoded(path)?;
    if decoded.contains(&0) {
        return None;
    }
    let mut relative = PathBuf::new();
    for name in decoded.split(|&byte| byte == b'/').filter(|name| !name.is_empty()) {
        if name.starts_with(b".") {
            return None;
        }
        relative.push(OsStr::from_bytes(name));
    }
    if decoded.is_empty() || decoded.ends_with(b"/") {
        relative.push(INDEX);
    }
    let found = std::fs::canonicalize(root.join(relative)).ok()?;
    let inside = found.strip_prefix(root).ok()?;
    let hidden = inside.iter().any(|name| name.as_bytes().starts_with(b"."));
    (!hidden && found.is_file()).then_some(found)
}

/// `text` with each `%` and two hex digits after it read as the byte they spell; none where a `%`
/// has no two hex digits after it.
fn percent_decoded(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'%' {
            decoded.push(bytes[at]);
            at += 1;
            continue;
        }
        let digits =
            bytes.get(at + 1..at + 3).filter(|digits| digits.iter().all(u8::is_ascii_hexdigit))?;
        let hex = |digit: u8| char::from(digit).to_digit(16).unwrap_or(0) as u8;
        decoded.push(hex(digits[0]) * 16 + hex(digits[1]));
        at += 3;
    }
    Some(decoded)
}

/// The type a file is sent as, by its extension ([`TYPES`]); bytes, where it has none known.
fn content_type(path: &Path) -> &'static str {
    let extension = path.extension().map(|ext| ext.to_string_lossy().to_ascii_lowercase());
    extension
        .and_then(|ext| TYPES.iter().find(|(known, _)| *known == ext))
        .map_or(BYTES, |&(_, kind)| kind)
}

/// An answer: its status, its body's type and length, the body, and whether it says which methods
/// are allowed (a 405's).
struct Answer {
    status: (u16, &'static str),
    kind: &'static str,
    length: u64,
    body: Body,
    allow: bool,
}

/// An answer's body: a file, or a few words for an error.
enum Body {
    File(std::fs::File),
    Text(&'static str),
}

impl Answer {
    /// An error, its reason its body.
    fn error(code: u16, reason: &'static str) -> Self {
        let kind = "text/plain; charset=utf-8";
        let length = reason.len() as u64;
        Answer { status: (code, reason), kind, length, body: Body::Text(reason), allow: false }
    }

    /// Send it on `stream`: the status, [`ISOLATION`] and the rest of the headers, then the body
    /// unless it's left out (`HEAD`'s answer); the connection then closes.
    fn send(self, stream: &mut TcpStream, body: bool) -> std::io::Result<()> {
        let (code, reason) = self.status;
        let mut head = format!("HTTP/1.1 {code} {reason}\r\n");
        for (key, value) in ISOLATION.iter().chain(EVERY_ANSWER) {
            head.push_str(&format!("{key}: {value}\r\n"));
        }
        head.push_str(&format!("Content-Type: {}\r\n", self.kind));
        head.push_str(&format!("Content-Length: {}\r\n", self.length));
        if self.allow {
            head.push_str("Allow: GET, HEAD\r\n");
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes())?;
        if body {
            match self.body {
                Body::File(mut file) => {
                    std::io::copy(&mut file, stream)?;
                }
                Body::Text(text) => stream.write_all(text.as_bytes())?,
            }
        }
        stream.flush()
    }
}

/// The headers that make a page cross-origin isolated, sent with every answer: the page is kept
/// apart from windows of other sites (COOP), and loads nothing from another that doesn't agree to
/// it (COEP) — the two a browser asks of a page before it gets `SharedArrayBuffer` — and its own
/// files agree to be loaded by itself alone (CORP).
const ISOLATION: &[(&str, &str)] = &[
    ("Cross-Origin-Opener-Policy", "same-origin"),
    ("Cross-Origin-Embedder-Policy", "require-corp"),
    ("Cross-Origin-Resource-Policy", "same-origin"),
];
/// The other headers every answer gets: nothing kept in the browser's cache (the files are right
/// here, and a game updated in place is seen at once), types taken as sent, and the connection
/// closed after it.
const EVERY_ANSWER: &[(&str, &str)] = &[
    ("Cache-Control", "no-store"),
    ("X-Content-Type-Options", "nosniff"),
    ("Connection", "close"),
];
/// The page a folder's address stands for.
const INDEX: &str = "index.html";
/// How long a connection may take to send its request before it's dropped.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a request's head may be.
const MAX_HEAD: usize = 64 * 1024;
/// The type of a file whose extension isn't known.
const BYTES: &str = "application/octet-stream";
/// The types files are sent as, by extension: pages, scripts and WebAssembly (which a browser
/// compiles while it downloads only when sent as such), data, images, sound, video and fonts.
/// Godot's `.pck`, and other engines' data, are bytes.
const TYPES: &[(&str, &str)] = &[
    ("html", "text/html; charset=utf-8"),
    ("htm", "text/html; charset=utf-8"),
    ("js", "text/javascript; charset=utf-8"),
    ("mjs", "text/javascript; charset=utf-8"),
    ("wasm", "application/wasm"),
    ("json", "application/json"),
    ("css", "text/css; charset=utf-8"),
    ("txt", "text/plain; charset=utf-8"),
    ("xml", "application/xml"),
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("ico", "image/x-icon"),
    ("bmp", "image/bmp"),
    ("wav", "audio/wav"),
    ("ogg", "audio/ogg"),
    ("oga", "audio/ogg"),
    ("opus", "audio/ogg"),
    ("mp3", "audio/mpeg"),
    ("m4a", "audio/mp4"),
    ("flac", "audio/flac"),
    ("mp4", "video/mp4"),
    ("webm", "video/webm"),
    ("ogv", "video/ogg"),
    ("woff", "font/woff"),
    ("woff2", "font/woff2"),
    ("ttf", "font/ttf"),
    ("otf", "font/otf"),
    ("pck", BYTES),
    ("data", BYTES),
    ("bin", BYTES),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proton::tests::scratch;

    /// A game's folder served on a port of its own, beside a folder it mustn't reach: its root,
    /// the address requests must be for, and the folder holding both.
    fn served(tag: &str) -> (PathBuf, String, PathBuf) {
        let base = crate::canonical(&scratch(tag));
        let (root, outside) = (base.join("game"), base.join("outside"));
        for dir in [root.join("sub"), root.join(".itch"), outside.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for (file, text) in [
            (root.join("index.html"), "<!doctype html><title>game</title>"),
            (root.join("game.wasm"), "\0asm"),
            (root.join("game.pck"), "GDPC"),
            (root.join("game.js"), "var x;"),
            (root.join("sub/a b.png"), "png"),
            (root.join("sub/index.html"), "sub page"),
            (root.join(".itch/receipt.json.gz"), "receipt"),
            (root.join(".hidden"), "hidden"),
            (outside.join("secret"), "secret"),
        ] {
            std::fs::write(file, text).unwrap();
        }
        std::os::unix::fs::symlink(&outside, root.join("out")).unwrap();
        std::os::unix::fs::symlink(root.join("game.js"), root.join("linked.js")).unwrap();
        std::os::unix::fs::symlink(root.join(".itch"), root.join("receipts")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
        let (serving, address) = (root.clone(), host.clone());
        std::thread::spawn(move || serve(listener, &serving, &address));
        (root, host, base)
    }

    /// The answer to `request`, sent raw to `host`: its status line and headers, and its body.
    fn ask(host: &str, request: &str) -> (String, Vec<u8>) {
        let mut stream = TcpStream::connect(host).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let end = answer.windows(4).position(|window| window == b"\r\n\r\n").unwrap();
        (String::from_utf8_lossy(&answer[..end]).into_owned(), answer[end + 4..].to_vec())
    }

    /// A `GET` for `path`, for `host`.
    fn get(host: &str, path: &str) -> (String, Vec<u8>) {
        ask(host, &format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nAccept: */*\r\n\r\n"))
    }

    /// The value of the header `key` in `head`.
    fn header<'a>(head: &'a str, key: &str) -> Option<&'a str> {
        head.lines().skip(1).find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case(key).then(|| value.trim())
        })
    }

    /// The game's files are sent whole, each as its type — a page, a script, WebAssembly (which
    /// browsers compile while it loads only when so typed), Godot's pack as bytes, an image whose
    /// name has a space — a folder's address being its index.html, a query aside, a link inside
    /// the folder followed. Every answer, an error's too, carries the isolation headers.
    #[test]
    fn the_games_files_are_sent_with_their_types_and_the_isolation_headers() {
        let (root, host, base) = served("server_files");
        for (path, kind, file) in [
            ("/index.html", "text/html; charset=utf-8", "index.html"),
            ("/", "text/html; charset=utf-8", "index.html"),
            ("/index.html?v=2#top", "text/html; charset=utf-8", "index.html"),
            ("/game.wasm", "application/wasm", "game.wasm"),
            ("/game.pck", "application/octet-stream", "game.pck"),
            ("/game.js", "text/javascript; charset=utf-8", "game.js"),
            ("/linked.js", "text/javascript; charset=utf-8", "game.js"),
            ("/sub/a%20b.png", "image/png", "sub/a b.png"),
            ("/sub/", "text/html; charset=utf-8", "sub/index.html"),
            ("//sub//index.html", "text/html; charset=utf-8", "sub/index.html"),
        ] {
            let (head, body) = get(&host, path);
            let expected = std::fs::read(root.join(file)).unwrap();
            assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{path}: {head}");
            assert_eq!(header(&head, "Content-Type"), Some(kind), "{path}");
            assert_eq!(header(&head, "Content-Length"), Some(&*expected.len().to_string()));
            assert_eq!(body, expected, "{path}");
        }
        for path in ["/index.html", "/no-such-file"] {
            let (head, _) = get(&host, path);
            for (key, value) in ISOLATION.iter().chain(EVERY_ANSWER) {
                assert_eq!(header(&head, key), Some(*value), "{path}: {head}");
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// `HEAD` is answered as `GET` is, but with no body; any other method with 405 and the two
    /// allowed; a request for another address than the game's, or for none, is refused; and what
    /// isn't an HTTP request is answered 400.
    #[test]
    fn requests_other_than_reading_the_games_files_are_refused() {
        let (_, host, base) = served("server_methods");
        let (head, body) = ask(&host, &format!("HEAD /game.js HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
        assert_eq!(header(&head, "Content-Length"), Some("6"));
        assert!(body.is_empty());
        let (head, _) = ask(&host, &format!("POST / HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        assert!(head.starts_with("HTTP/1.1 405 Method Not Allowed"), "{head}");
        assert_eq!(header(&head, "Allow"), Some("GET, HEAD"));
        for request in [
            "GET / HTTP/1.1\r\nHost: evil.example:8060\r\n\r\n".to_string(),
            "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n".to_string(),
            "GET / HTTP/1.1\r\n\r\n".to_string(),
        ] {
            let (head, body) = ask(&host, &request);
            assert!(head.starts_with("HTTP/1.1 403 Forbidden"), "{request:?}: {head}");
            assert_eq!(body, b"Forbidden");
        }
        for request in ["nonsense\r\n\r\n", "GET /\r\n\r\n", "GET / SPDY/3\r\nHost: x\r\n\r\n"] {
            let (head, _) = ask(&host, request);
            assert!(head.starts_with("HTTP/1.1 400 Bad Request"), "{request:?}: {head}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Nothing outside the game's folder is sent, however the path is spelled — `..`, plain or
    /// percent-encoded, or a link leading out — nor anything hidden in it, by its own name or
    /// through a link, nor a folder named without its `/` (which has no page), nor a path
    /// spelled wrong.
    #[test]
    fn nothing_outside_the_games_folder_or_hidden_in_it_is_sent() {
        let (_, host, base) = served("server_outside");
        for path in [
            "/../outside/secret",
            "/sub/../../outside/secret",
            "/%2e%2e/outside/secret",
            "/%2E%2E%2Foutside%2Fsecret",
            "/sub/..%2f..%2foutside/secret",
            "/out/secret",
            "/.itch/receipt.json.gz",
            "/%2eitch/receipt.json.gz",
            "/.hidden",
            "/receipts/receipt.json.gz",
            "/./index.html",
            "/sub",
            "/index.html%00.png",
            "/%zz",
            "/%2",
            "index.html",
            "http://127.0.0.1/index.html",
        ] {
            let (head, body) = get(&host, path);
            assert!(head.starts_with("HTTP/1.1 404 Not Found"), "{path}: {head}");
            assert_eq!(body, b"Not Found", "{path}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A page's name goes into its address percent-encoded where it must be.
    #[test]
    fn a_pages_name_is_percent_encoded_for_its_address() {
        assert_eq!(encoded(OsStr::new("index.html")), "index.html");
        assert_eq!(encoded(OsStr::new("My Game (web).html")), "My%20Game%20%28web%29.html");
        assert_eq!(encoded(OsStr::new("jeu-été~1.htm")), "jeu-%C3%A9t%C3%A9~1.htm");
        assert_eq!(percent_decoded("jeu-%C3%A9t%C3%A9~1.htm").unwrap(), "jeu-été~1.htm".as_bytes());
    }
}
