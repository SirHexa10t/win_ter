//! The game a run names ([`find`]), and what runs it ([`Kind`]): a Windows game's `.exe`, or a web
//! game's page — named itself, or by its folder: the one `.exe` in it that is no helper
//! ([`exe_in`]), else its `index.html`.

use std::path::{Path, PathBuf};

/// What runs a game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A Windows game, its `.exe` run through Proton.
    Windows,
    /// A web game, its page (an `.html`) run in a browser.
    Web,
}

/// The game `named`, whole (links followed), and what runs it: an `.html` (or `.htm`) is a web
/// game's page, and any other file a Windows game's `.exe`; a folder's game is its one `.exe`
/// ([`exe_in`]) — or, where it holds none but helpers, its `index.html`, a web export's page.
pub(crate) fn find(named: &Path) -> Result<(PathBuf, Kind), String> {
    let path = match std::fs::canonicalize(named) {
        Ok(folder) if folder.is_dir() => return in_folder(&folder),
        Ok(file) if file.is_file() => file,
        _ => return Err(format!("{} is no file", named.display())),
    };
    let page = path
        .extension()
        .is_some_and(|ext| WEB_PAGES.iter().any(|page| ext.eq_ignore_ascii_case(page)));
    Ok((path, if page { Kind::Web } else { Kind::Windows }))
}

/// The game in `folder`: its one `.exe` ([`exe_in`]), which wins over a page beside it, as NW.js
/// games ship one; else, where it has no `.exe` but helpers, its [`WEB_ENTRY`]. Where it has
/// neither, or several `.exe` files, why not.
fn in_folder(folder: &Path) -> Result<(PathBuf, Kind), String> {
    let why = match exe_in(folder) {
        Ok(exe) => return Ok((exe, Kind::Windows)),
        Err(why) => why,
    };
    let page = folder.join(WEB_ENTRY);
    match (page.is_file(), why) {
        (true, NoGame::NoExe | NoGame::OnlyHelpers(_)) => Ok((page, Kind::Web)),
        (false, NoGame::NoExe) => {
            Err(format!("{} holds no game: no .exe, and no {WEB_ENTRY}", folder.display()))
        }
        (_, why) => Err(why.said(folder)),
    }
}

/// The page a web game's folder opens on.
pub(crate) const WEB_ENTRY: &str = "index.html";
/// The extensions of a web game's page.
const WEB_PAGES: &[&str] = &["html", "htm"];

/// Why a folder names no `.exe` ([`exe_in`]).
#[derive(Debug, PartialEq)]
enum NoGame {
    /// It holds none.
    NoExe,
    /// It couldn't be read: why.
    Unreadable(String),
    /// It holds only the helpers games ship beside themselves, by name.
    OnlyHelpers(String),
    /// It holds several, by name.
    Several(String),
}

impl NoGame {
    /// The message for `folder`.
    fn said(&self, folder: &Path) -> String {
        let folder = folder.display();
        match self {
            NoGame::NoExe => format!("{folder} holds no .exe"),
            NoGame::Unreadable(err) => format!("{folder}: {err}"),
            NoGame::OnlyHelpers(names) => {
                format!("{folder} holds only helpers ({names}) — name the .exe to run")
            }
            NoGame::Several(names) => {
                format!("{folder} holds several .exe files — name the one to run: {names}")
            }
        }
    }
}

/// The game in `folder`, named by its folder: the one `.exe` right in it, the helpers games ship
/// beside themselves aside ([`HELPER_EXES`]). None, or several, is said, naming what's there.
fn exe_in(folder: &Path) -> Result<PathBuf, NoGame> {
    let mut exes: Vec<PathBuf> = std::fs::read_dir(folder)
        .map_err(|err| NoGame::Unreadable(err.to_string()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        })
        .collect();
    exes.sort();
    let names = |exes: &[&PathBuf]| -> String {
        let names: Vec<_> = exes
            .iter()
            .filter_map(|exe| exe.file_name())
            .map(|name| name.to_string_lossy())
            .collect();
        names.join(", ")
    };
    let games: Vec<&PathBuf> = exes.iter().filter(|exe| !is_helper(exe)).collect();
    match games.as_slice() {
        [game] => Ok(game.to_path_buf()),
        [] if exes.is_empty() => Err(NoGame::NoExe),
        [] => Err(NoGame::OnlyHelpers(names(&exes.iter().collect::<Vec<_>>()))),
        several => Err(NoGame::Several(names(several))),
    }
}

/// Whether `exe` is one of the helpers games ship beside themselves, by its name's start.
fn is_helper(exe: &Path) -> bool {
    let name =
        exe.file_name().map(|name| name.to_string_lossy().to_lowercase()).unwrap_or_default();
    HELPER_EXES.iter().any(|helper| name.starts_with(helper))
}

/// The starts of the names of the `.exe` files games ship beside themselves that are no game:
/// Unity's crash handler and other crash reporters, uninstallers, runtime installers, and the
/// notification helper NW.js games (RPG Maker's among them) bring along.
const HELPER_EXES: &[&str] = &[
    "unitycrashhandler",
    "crashreport",
    "crashpad",
    "unins",
    "uninstall",
    "vc_redist",
    "vcredist",
    "dxsetup",
    "oalinst",
    "physx",
    "dotnet",
    "notification_helper",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proton::tests::scratch;

    /// A game named by its folder is the one `.exe` in it, Unity's crash handler, an uninstaller
    /// and NW.js's notification helper aside; a folder with several is answered with their names,
    /// as is one with none, or only helpers.
    #[test]
    fn a_game_named_by_its_folder_is_its_one_exe() {
        let base = scratch("exe_in");
        let folder = |name: &str, files: &[&str]| {
            let dir = base.join(name);
            std::fs::create_dir_all(dir.join("Data.exe")).unwrap(); // a folder named like one is none
            for file in files {
                std::fs::write(dir.join(file), "MZ").unwrap();
            }
            dir
        };
        let unity = folder(
            "unity",
            &["Some Game.exe", "UnityCrashHandler64.exe", "unins000.exe", "readme.txt"],
        );
        assert_eq!(exe_in(&unity), Ok(unity.join("Some Game.exe")));
        let nwjs = folder("nwjs", &["Game.exe", "notification_helper.exe"]);
        assert_eq!(exe_in(&nwjs), Ok(nwjs.join("Game.exe")));
        let upper = folder("upper", &["GAME.EXE"]);
        assert_eq!(exe_in(&upper), Ok(upper.join("GAME.EXE")));
        let two = folder("two", &["game.exe", "launcher.exe", "UnityCrashHandler64.exe"]);
        let several = exe_in(&two).unwrap_err();
        assert_eq!(several, NoGame::Several("game.exe, launcher.exe".into()));
        assert!(
            several.said(&two).ends_with(
                "holds several .exe files — name the one to run: game.exe, launcher.exe"
            ),
            "{}",
            several.said(&two)
        );
        let none = folder("none", &["readme.txt"]);
        assert_eq!(exe_in(&none), Err(NoGame::NoExe));
        assert!(NoGame::NoExe.said(&none).ends_with("holds no .exe"));
        let helpers = folder("helpers", &["unins000.exe", "vc_redist.x64.exe"]);
        let only = exe_in(&helpers).unwrap_err();
        assert!(
            only.said(&helpers).ends_with(
                "holds only helpers (unins000.exe, vc_redist.x64.exe) — name the .exe to run"
            ),
            "{}",
            only.said(&helpers)
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// What runs a game follows from what is named: an .html or .htm (in any case) is a web game's
    /// page, and any other file a Windows game's .exe, each whole, links followed. A folder's one
    /// .exe wins over an index.html beside it (NW.js games ship one), which is the game where the
    /// folder has no .exe but helpers. A folder with neither, or with several .exe files, and a
    /// path to nothing are said so.
    #[test]
    fn a_game_is_told_apart_by_what_is_named() {
        let base = crate::canonical(&scratch("find"));
        let folder = |name: &str, files: &[&str]| {
            let dir = base.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            for file in files {
                std::fs::write(dir.join(file), "").unwrap();
            }
            dir
        };
        let web = folder("web", &["index.html", "game.wasm", "game.pck"]);
        assert_eq!(find(&web), Ok((web.join("index.html"), Kind::Web)));
        assert_eq!(find(&web.join("index.html")), Ok((web.join("index.html"), Kind::Web)));
        let page = folder("page", &["Game.HTM"]);
        assert_eq!(find(&page.join("Game.HTM")), Ok((page.join("Game.HTM"), Kind::Web)));
        let nwjs = folder("nwjs", &["Game.exe", "index.html", "notification_helper.exe"]);
        assert_eq!(find(&nwjs), Ok((nwjs.join("Game.exe"), Kind::Windows)));
        assert_eq!(find(&nwjs.join("index.html")), Ok((nwjs.join("index.html"), Kind::Web)));
        let helped = folder("helped", &["unins000.exe", "index.html"]);
        assert_eq!(find(&helped), Ok((helped.join("index.html"), Kind::Web)));
        let tool = folder("tool", &["setup.bat"]);
        assert_eq!(find(&tool.join("setup.bat")), Ok((tool.join("setup.bat"), Kind::Windows)));
        std::os::unix::fs::symlink(nwjs.join("Game.exe"), base.join("linked.exe")).unwrap();
        assert_eq!(find(&base.join("linked.exe")), Ok((nwjs.join("Game.exe"), Kind::Windows)));

        let said = |named: &Path| find(named).unwrap_err();
        let empty = folder("empty", &["readme.txt"]);
        assert_eq!(
            said(&empty),
            format!("{} holds no game: no .exe, and no index.html", empty.display())
        );
        let several = folder("several", &["a.exe", "b.exe", "index.html"]);
        assert!(
            said(&several)
                .ends_with("holds several .exe files — name the one to run: a.exe, b.exe")
        );
        let helpers = folder("helpers", &["unins000.exe"]);
        assert!(
            said(&helpers).ends_with("holds only helpers (unins000.exe) — name the .exe to run")
        );
        assert_eq!(said(Path::new("/no/such/game")), "/no/such/game is no file");
        let _ = std::fs::remove_dir_all(&base);
    }
}
