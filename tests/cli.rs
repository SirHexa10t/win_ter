//! The `win_ter` binary, run as a user runs it: against stand-in Protons (a script that
//! reports what it sees) and stand-in homes, each a scratch folder of its own. The tests that start
//! a real sandbox skip, saying so, where bubblewrap can't make one (no bwrap, or no user
//! namespaces, as in some containers).

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A scratch folder for one test, standing in for a home: empty, gone afterwards.
fn scratch_home(tag: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("win_ter_cli_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    home
}

/// Whether bubblewrap can make a sandbox here; where not, the test says it skips.
fn sandboxes() -> bool {
    let made =
        Command::new("bwrap").args(["--ro-bind", "/", "/", "true"]).stderr(Stdio::null()).status();
    let can = matches!(made, Ok(status) if status.success());
    if !can {
        eprintln!("skipped: bubblewrap can't make a sandbox here");
    }
    can
}

/// Whether pasta can give a sandbox a network of its own here (it's installed, and there's a network
/// to copy); where not, the test says it skips.
fn pasta_networks() -> bool {
    let ran = Command::new("pasta")
        .args(["--config-net", "--quiet", "--", "true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let can = matches!(ran, Ok(status) if status.success());
    if !can {
        eprintln!("skipped: pasta can't give a sandbox a network here");
    }
    can
}

/// A stand-in Proton in `dir`: its script (`body`), its version file, and — where `wayland` says
/// so — Wine's Wayland driver and the switch for it, which is what makes a Proton run games on
/// Wayland.
fn fake_proton(dir: &Path, version: &str, wayland: bool, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    let switch = if wayland { "# reads PROTON_ENABLE_WAYLAND\n" } else { "" };
    std::fs::write(dir.join("proton"), format!("{body}{switch}")).unwrap();
    std::fs::set_permissions(dir.join("proton"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.join("version"), format!("{version}\n")).unwrap();
    if wayland {
        let driver = dir.join("files/lib/wine/x86_64-unix/winewayland.so");
        std::fs::create_dir_all(driver.parent().unwrap()).unwrap();
        std::fs::write(driver, "").unwrap();
    }
}

/// A `shortcuts.vdf` the way Steam writes one (binary KeyValues): a map per non-Steam game an
/// account added, with the id Steam gave it, its title, and its .exe, quoted.
fn shortcuts_vdf(games: &[(u32, &str, &Path)]) -> Vec<u8> {
    let mut vdf = b"\x00shortcuts\x00".to_vec();
    for (index, (id, title, exe)) in games.iter().enumerate() {
        vdf.extend(format!("\x00{index}\x00\x02appid\x00").bytes());
        vdf.extend(id.to_le_bytes());
        vdf.extend(
            format!("\x01AppName\x00{title}\x00\x01Exe\x00\"{}\"\x00\x08", exe.display()).bytes(),
        );
    }
    vdf.extend(b"\x08\x08");
    vdf
}

/// A home whose Steam has a non-Steam game added — its .exe, and the prefix Proton made under the
/// id Steam gave it, holding a marker file — for `--proton-continue-prefix` and
/// `--proton-copy-prefix`: the home, the .exe, the prefix's folder, and where a stand-in Proton
/// goes.
fn home_with_steam_prefix(tag: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let home = scratch_home(tag);
    let steam = home.join(".local/share/Steam");
    let (exe, prefix) =
        (home.join("games/ice/Game.exe"), steam.join("steamapps/compatdata/3640112877"));
    for dir in
        [&home.join("games/ice"), &prefix.join("pfx"), &steam.join("userdata/76197245/config")]
    {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(&exe, "MZ").unwrap();
    std::fs::write(prefix.join("pfx/marker"), "Steam's").unwrap();
    let shortcuts = shortcuts_vdf(&[(3_640_112_877, "itchio-Cirno-ice-shave", &exe)]);
    std::fs::write(steam.join("userdata/76197245/config/shortcuts.vdf"), shortcuts).unwrap();
    let proton = home.join("protons/stand-in");
    (home, exe, prefix, proton)
}

/// The game runs through Proton inside a sandbox, tried here with a stand-in Proton: a script that
/// reports what it sees there. Proton's verb, then the game and its arguments as given; a home of
/// its own, in the game's own folder under `~/Games/manual_run_proton_prefixes`, writable; no
/// network but the loopback; nothing of the user's home but the game's folders; the Wayland socket,
/// the driver's switch and no X display; the syscall filter in place, and no user namespace to be
/// made. The game's exit status is the run's.
#[test]
fn the_game_runs_in_a_sandbox_that_sees_only_its_own_folders() {
    if !sandboxes() {
        return;
    }
    let home = scratch_home("sandbox");
    let (game, proton, runtime) =
        (home.join("games/Some Game"), home.join("protons/stand-in"), home.join("run"));
    for dir in [&game, &runtime] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(home.join("secret.txt"), "the user's own").unwrap();
    std::fs::write(game.join("game.exe"), "MZ").unwrap();
    std::fs::write(runtime.join("wayland-test"), "").unwrap(); // stands in for the compositor's socket
    let report = game.join("report");
    let script = format!(
        r#"#!/bin/sh
{{
echo "verb=$1"; shift
echo "game=$1"; shift
echo "args=$*"
echo "home=$HOME"
echo "wayland=$WAYLAND_DISPLAY $PROTON_ENABLE_WAYLAND"
echo "display=${{DISPLAY:-none}}"
echo "data=$STEAM_COMPAT_DATA_PATH"
echo "interfaces=$(grep -c : /proc/net/dev)"
[ -e '{secret}' ] && echo secret=seen || echo secret=hidden
[ -e "$XDG_RUNTIME_DIR/wayland-test" ] && echo socket=there || echo socket=missing
touch "$HOME/written" && echo home=writable
grep '^Seccomp:' /proc/self/status
unshare -U true 2>/dev/null && echo userns=made || echo userns=refused
}} > '{report}'
exit 7
"#,
        secret = home.join("secret.txt").display(),
        report = report.display(),
    );
    fake_proton(&proton, "100 stand-in-proton", true, &script);

    let out = Command::new(env!("CARGO_BIN_EXE_win_ter"))
        .args(["--no-performance", "--proton"])
        .arg(&proton)
        .arg(game.join("game.exe"))
        .args(["-windowed", "two words"])
        .env("HOME", &home)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env_remove("DISPLAY")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .expect("run win_ter");
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(7), "the game's status is the run's: {said}");
    assert!(said.contains("win_ter: stand-in-proton on Wayland, network off"), "{said}");

    let prefixes: Vec<PathBuf> = std::fs::read_dir(home.join("Games/manual_run_proton_prefixes"))
        .expect("the game's own folder is made under ~/Games/manual_run_proton_prefixes")
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(prefixes.len(), 1, "{prefixes:?}");
    let prefix = &prefixes[0];
    assert!(prefix.file_name().unwrap().to_string_lossy().starts_with("Some Game-"), "{prefix:?}");
    let report = std::fs::read_to_string(&report).expect("the stand-in reported");
    let expected = [
        "verb=waitforexitandrun".to_string(),
        format!("game={}", game.join("game.exe").display()),
        "args=-windowed two words".to_string(),
        format!("home={}", prefix.join("home").display()),
        "wayland=wayland-test 1".to_string(),
        "display=none".to_string(),
        format!("data={}", prefix.display()),
        "interfaces=1".to_string(),
        "secret=hidden".to_string(),
        "socket=there".to_string(),
        "home=writable".to_string(),
        // The syscall filter (x86-64's) holds the game: no namespace of its own, by it or by bubblewrap.
        format!("Seccomp:\t{}", if cfg!(target_arch = "x86_64") { 2 } else { 0 }),
        "userns=refused".to_string(),
    ];
    assert_eq!(report.lines().collect::<Vec<_>>(), expected);
    assert!(
        prefix.join("home/written").exists(),
        "what the game writes in its home stays, in its own folder"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// A game given the network runs under pasta, in a network of its own: tried with a stand-in Proton
/// that reports who it is, its capabilities, where its name lookups go, and whether it reaches what
/// listens on this computer — on the loopback, and on an abstract socket, which a network shared
/// with this computer would show it. It is the user, with no capabilities at all; its lookups go to
/// pasta; and neither listener hears from it. The game's status is the run's.
#[test]
fn a_game_given_the_network_reaches_nothing_that_listens_on_this_computer() {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixListener};
    if !sandboxes() || !pasta_networks() {
        return;
    }
    let home = scratch_home("network");
    let (game, proton, runtime) =
        (home.join("games/Online"), home.join("protons/stand-in"), home.join("run"));
    for dir in [&game, &runtime] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(game.join("game.exe"), "MZ").unwrap();
    std::fs::write(runtime.join("wayland-test"), "").unwrap(); // stands in for the compositor's socket
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let name = format!("win_ter_cli_network_{}", std::process::id());
    let abstract_listener =
        UnixListener::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes()).unwrap()).unwrap();
    abstract_listener.set_nonblocking(true).unwrap();
    let report = game.join("report");
    let script = format!(
        r#"#!/bin/bash
{{
echo "user=$(id -u):$(id -g)"
grep -E '^Cap(Prm|Eff|Bnd|Amb):' /proc/self/status | tr -d '\t'
grep -v '^#' /etc/resolv.conf
python3 -I -c '
import socket, sys
def attempt(family, address):
    with socket.socket(family, socket.SOCK_STREAM) as s:
        s.settimeout(2)
        try:
            s.connect(address)
            return "reached"
        except OSError:
            return "unreached"
print("loopback=" + attempt(socket.AF_INET, ("127.0.0.1", int(sys.argv[1]))))
print("abstract=" + attempt(socket.AF_UNIX, "\0" + sys.argv[2]))
' {port} {name}
}} > '{report}' 2>&1
exit 6
"#,
        report = report.display(),
    );
    fake_proton(&proton, "100 stand-in-proton", true, &script);

    let out = Command::new(env!("CARGO_BIN_EXE_win_ter"))
        .args(["--no-performance", "--network", "--proton"])
        .arg(&proton)
        .arg(game.join("game.exe"))
        .env("HOME", &home)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env_remove("DISPLAY")
        .env_remove("XDG_CACHE_HOME")
        .output()
        .expect("run win_ter");
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(6), "the game's status is the run's: {said}");
    assert!(said.contains("win_ter: stand-in-proton on Wayland, network on"), "{said}");
    // SAFETY: getuid and getgid take nothing, and can't fail.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let none = "0000000000000000";
    let expected = [
        format!("user={uid}:{gid}"),
        format!("CapPrm:{none}"),
        format!("CapEff:{none}"),
        format!("CapBnd:{none}"),
        format!("CapAmb:{none}"),
        "nameserver 169.254.1.1".to_string(),
        "loopback=unreached".to_string(),
        "abstract=unreached".to_string(),
    ];
    let report = std::fs::read_to_string(&report).expect("the stand-in reported");
    assert_eq!(report.lines().collect::<Vec<_>>(), expected, "{said}");
    let heard = |accepted: std::io::Result<()>| !matches!(accepted, Err(err) if err.kind() == std::io::ErrorKind::WouldBlock);
    assert!(!heard(listener.accept().map(drop)), "the loopback listener heard from the game");
    assert!(!heard(abstract_listener.accept().map(drop)), "the abstract listener heard from it");
    assert!(home.join(".cache/win_ter/resolv.conf").is_file());
    let _ = std::fs::remove_dir_all(&home);
}

/// Another of this computer's IPv4 addresses than the one pasta's namespace takes as its own (the
/// default route's interface's): docker0's, say. None where there's none.
fn another_address() -> Option<std::net::Ipv4Addr> {
    let routes = std::fs::read_to_string("/proc/net/route").ok()?;
    let default = routes.lines().skip(1).find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let default = fields.get(1) == Some(&"00000000") && fields.get(7) == Some(&"00000000");
        default.then(|| fields[0].to_string())
    })?;
    let listed = Command::new("ip").args(["-4", "-o", "addr", "show", "up"]).output().ok()?;
    String::from_utf8_lossy(&listed.stdout).lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (iface, addr) = (*fields.get(1)?, *fields.get(3)?);
        (iface != "lo" && iface != default).then_some(())?;
        addr.split('/').next()?.parse().ok()
    })
}

/// A game given the network is kept off the local network, and off this computer: inside, a local
/// address is refused at once, while the internet and pasta's address for name lookups are routed;
/// the rules can't be taken away; and a listener on another of this computer's addresses
/// (docker0's, say, where there's one) is refused too. With --network-lan, the local address is
/// routed as well — and this computer's addresses still refused.
#[test]
fn a_game_given_the_network_is_kept_off_the_local_network_unless_let() {
    if !sandboxes() || !pasta_networks() {
        return;
    }
    let home = scratch_home("lan");
    let (game, proton, runtime) =
        (home.join("games/Online"), home.join("protons/stand-in"), home.join("run"));
    for dir in [&game, &runtime] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(game.join("game.exe"), "MZ").unwrap();
    std::fs::write(runtime.join("wayland-test"), "").unwrap();
    let other = another_address();
    let listener = other.map(|addr| std::net::TcpListener::bind((addr, 0)).unwrap());
    let port = listener.as_ref().map_or(0, |listener| listener.local_addr().unwrap().port());
    let report = game.join("report");
    let script = r#"#!/bin/bash
{
for addr in 10.11.12.13 169.254.1.1 1.1.1.1; do
    ip -4 route get "$addr" 2>&1 | head -n1 | sed -E 's/^([0-9.]+) .*/\1 routed/'
done
if [ -d /proc/sys/net/ipv6 ]; then ip -6 route get fd00::1 2>&1 | head -n1; else echo no-ipv6; fi
ip rule del priority 100 2>&1 | head -n1
python3 -I -c '
import socket, sys
if not sys.argv[1]:
    print("own=none")
    sys.exit()
with socket.socket() as s:
    s.settimeout(2)
    try:
        s.connect((sys.argv[1], int(sys.argv[2])))
        print("own=reached")
    except PermissionError:
        print("own=refused")
    except OSError:
        print("own=unreached")
' "@OTHER@" "@PORT@"
} > "@REPORT@" 2>&1
"#
    .replace("@OTHER@", &other.map(|addr| addr.to_string()).unwrap_or_default())
    .replace("@PORT@", &port.to_string())
    .replace("@REPORT@", &report.to_string_lossy());
    fake_proton(&proton, "100 stand-in-proton", true, &script);
    let run = |flag: &str| {
        let _ = std::fs::remove_file(&report);
        let out = Command::new(env!("CARGO_BIN_EXE_win_ter"))
            .args(["--no-performance", flag, "--proton"])
            .arg(&proton)
            .arg(game.join("game.exe"))
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("WAYLAND_DISPLAY", "wayland-test")
            .env_remove("DISPLAY")
            .env_remove("XDG_CACHE_HOME")
            .output()
            .expect("run win_ter");
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{flag}: {said}");
        let report = std::fs::read_to_string(&report).expect("the stand-in reported");
        (said, report.lines().map(str::to_string).collect::<Vec<_>>())
    };
    let refused = "RTNETLINK answers: Permission denied";
    let own = if other.is_some() { "own=refused" } else { "own=none" };

    let (said, lines) = run("--network");
    assert!(said.contains("stand-in-proton on Wayland, network on (internet only)"), "{said}");
    assert_eq!(lines[..3], [refused, "169.254.1.1 routed", "1.1.1.1 routed"], "{said}");
    if std::path::Path::new("/proc/sys/net/ipv6").exists() {
        assert_eq!(lines[3], refused, "the local IPv6 ranges are refused too");
    }
    assert_eq!(lines[4..], ["RTNETLINK answers: Operation not permitted", own], "{said}");

    let (said, lines) = run("--network-lan");
    assert!(said.contains("stand-in-proton on Wayland, network on (local network too)"), "{said}");
    assert_eq!(lines[..3], ["10.11.12.13 routed", "169.254.1.1 routed", "1.1.1.1 routed"]);
    assert_ne!(lines[3], refused, "the local IPv6 ranges are let through as well");
    assert_eq!(lines[4..], ["RTNETLINK answers: Operation not permitted", own], "{said}");
    drop(listener);
    let _ = std::fs::remove_dir_all(&home);
}

/// A run ends with win_ter, even killed outright: under pasta, the sandbox's command is sent
/// SIGTERM as win_ter ends (PR_SET_PDEATHSIG), and bubblewrap and the game end with it. Tried with
/// a stand-in Proton that says it started, then waits; win_ter is killed (SIGKILL), and nothing of
/// the run may be left within seconds — what is, is ended here.
#[test]
fn a_run_ends_with_win_ter_even_killed_outright() {
    use std::os::unix::ffi::OsStrExt;
    use std::time::{Duration, Instant};
    if !sandboxes() || !pasta_networks() {
        return;
    }
    let home = scratch_home("killed");
    let (game, proton, runtime) =
        (home.join("games/Held"), home.join("protons/stand-in"), home.join("run"));
    for dir in [&game, &runtime] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(game.join("game.exe"), "MZ").unwrap();
    std::fs::write(runtime.join("wayland-test"), "").unwrap();
    let started = game.join("started");
    let script = format!(
        "#!/bin/bash\ntouch '{}'\nexec -a '{}/held' sleep 120\n",
        started.display(),
        home.display()
    );
    fake_proton(&proton, "100 stand-in-proton", true, &script);
    let said = home.join("said");
    let mut run = Command::new(env!("CARGO_BIN_EXE_win_ter"))
        .args(["--no-performance", "--network", "--proton"])
        .arg(&proton)
        .arg(game.join("game.exe"))
        .env("HOME", &home)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env_remove("DISPLAY")
        .env_remove("XDG_CACHE_HOME")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&said).unwrap())
        .spawn()
        .expect("start win_ter");
    // The run's processes: every one whose command line names the scratch home.
    let held = || -> Vec<i32> {
        let mark = home.as_os_str().as_bytes();
        let entries = std::fs::read_dir("/proc").into_iter().flatten().filter_map(Result::ok);
        entries
            .filter_map(|entry| {
                let pid: i32 = entry.file_name().to_str()?.parse().ok()?;
                let cmdline = std::fs::read(entry.path().join("cmdline")).ok()?;
                cmdline.windows(mark.len()).any(|window| window == mark).then_some(pid)
            })
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while !started.exists() {
        let ended = run.try_wait().unwrap();
        let told = || std::fs::read_to_string(&said).unwrap_or_default();
        assert!(
            ended.is_none() && Instant::now() < deadline,
            "the stand-in never started: {}",
            told()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(held().len() >= 3, "pasta, bubblewrap and the game are found: {:?}", held());
    run.kill().unwrap();
    run.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut left = held();
    while !left.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        left = held();
    }
    for &pid in &left {
        // SAFETY: kill takes a number and a signal, and touches no memory.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    let _ = std::fs::remove_dir_all(&home);
    assert!(left.is_empty(), "left running after win_ter was killed: {left:?}");
}

/// A game that fails at its start on Wayland runs again on X11, as `--xwayland` runs it — asked
/// [Y/n] on a terminal, and run again with none to ask, as here. Tried with a stand-in Proton
/// that logs each run (on Wayland or X11, its display, the FSR4 switch) and fails on Wayland; the
/// second run's status is the run's. A game that ends cleanly isn't run again, nor one that fails
/// on X11 already. Proton's FSR4 upgrade is off, but for `--proton-fsr4-dont-unset`.
#[test]
fn a_game_that_fails_at_its_start_on_wayland_runs_again_on_x11() {
    if !sandboxes() || !Path::new("/tmp/.X11-unix").is_dir() {
        return;
    }
    let home = scratch_home("x11_retry");
    let (game, proton, runtime) =
        (home.join("games/Flaky"), home.join("protons/stand-in"), home.join("run"));
    for dir in [&game, &runtime] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(game.join("game.exe"), "MZ").unwrap();
    std::fs::write(runtime.join("wayland-test"), "").unwrap(); // stands in for the compositor's socket
    let log = game.join("runs");
    let script = format!(
        r#"#!/bin/sh
echo "${{PROTON_ENABLE_WAYLAND:-x11}} ${{DISPLAY:-none}} ${{PROTON_FSR4_UPGRADE:-unset}}" >> '{log}'
case "$3" in fine) exit 0 ;; broken) exit 4 ;; esac
[ -n "$PROTON_ENABLE_WAYLAND" ] && exit 3
exit 0
"#,
        log = log.display(),
    );
    fake_proton(&proton, "100 stand-in-proton", true, &script);
    let run = |options: &[&str], game_args: &[&str]| {
        let _ = std::fs::remove_file(&log);
        let out = Command::new(env!("CARGO_BIN_EXE_win_ter"))
            .args(["--no-performance", "--proton"])
            .arg(&proton)
            .args(options)
            .arg(game.join("game.exe"))
            .args(game_args)
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("WAYLAND_DISPLAY", "wayland-test")
            .env("DISPLAY", ":99")
            .env_remove("XAUTHORITY")
            .env_remove("PROTON_FSR4_UPGRADE")
            .output()
            .expect("run win_ter");
        let runs = std::fs::read_to_string(&log).unwrap_or_default();
        (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned(), runs)
    };

    let (status, said, runs) = run(&[], &[]);
    assert_eq!(status, Some(0), "the second run's status is the run's: {said}");
    assert_eq!(runs, "1 none 0\nx11 :99 0\n", "on Wayland, then on X11: {said}");
    assert!(said.contains("win_ter: the game ended with status 3, "), "{said}");
    assert!(said.contains(" s after it started, on Wayland\n"), "{said}");
    assert!(said.contains("win_ter: stand-in-proton on X11, network off"), "{said}");
    assert!(!said.contains("[Y/n]"), "with no terminal, nobody is asked: {said}");

    let (status, said, runs) = run(&["--proton-fsr4-dont-unset"], &["fine"]);
    assert_eq!((status, runs.as_str()), (Some(0), "1 none unset\n"), "{said}");
    assert!(!said.contains("ended with status"), "{said}");

    let (status, said, runs) = run(&["--xwayland"], &["broken"]);
    assert_eq!((status, runs.as_str()), (Some(4), "x11 :99 0\n"), "{said}");
    assert!(!said.contains("ended with status"), "{said}");
    let _ = std::fs::remove_dir_all(&home);
}

/// A game that hangs on Wayland, stopped with Ctrl+C at its start, runs again on X11 as one that
/// failed there does — with no terminal to ask, as here; on X11, Ctrl+C stops the run as it always
/// has. Tried with a stand-in Proton that logs each run and hangs on Wayland (and on X11 where its
/// argument says so), and Ctrl+C as a terminal sends it: to every process in the run's group.
#[test]
fn a_game_stopped_with_ctrl_c_at_its_start_on_wayland_runs_again_on_x11() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::time::{Duration, Instant};
    if !sandboxes() || !Path::new("/tmp/.X11-unix").is_dir() {
        return;
    }
    let home = scratch_home("ctrl_c");
    let (game, proton, runtime) =
        (home.join("games/Hangs"), home.join("protons/stand-in"), home.join("run"));
    for dir in [&game, &runtime] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(game.join("game.exe"), "MZ").unwrap();
    std::fs::write(runtime.join("wayland-test"), "").unwrap(); // stands in for the compositor's socket
    let log = game.join("runs");
    let script = format!(
        r#"#!/bin/sh
echo "${{PROTON_ENABLE_WAYLAND:-x11}}" >> '{log}'
[ -n "$PROTON_ENABLE_WAYLAND" ] || [ "$3" = hang ] && exec sleep 60
exit 0
"#,
        log = log.display(),
    );
    fake_proton(&proton, "100 stand-in-proton", true, &script);
    let run = |options: &[&str], game_args: &[&str]| {
        let _ = std::fs::remove_file(&log);
        let child = Command::new(env!("CARGO_BIN_EXE_win_ter"))
            .args(["--no-performance", "--proton"])
            .arg(&proton)
            .args(options)
            .arg(game.join("game.exe"))
            .args(game_args)
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("WAYLAND_DISPLAY", "wayland-test")
            .env("DISPLAY", ":99")
            .env_remove("XAUTHORITY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .expect("run win_ter");
        let started = Instant::now();
        while std::fs::read_to_string(&log).unwrap_or_default().is_empty() {
            assert!(started.elapsed() < Duration::from_secs(30), "the game never started");
            std::thread::sleep(Duration::from_millis(50));
        }
        let group = i32::try_from(child.id()).unwrap();
        // SAFETY: SIGINT to the group of the child just started, which leads it.
        unsafe { libc::kill(-group, libc::SIGINT) };
        let out = child.wait_with_output().unwrap();
        let runs = std::fs::read_to_string(&log).unwrap_or_default();
        (out.status, String::from_utf8_lossy(&out.stderr).into_owned(), runs)
    };

    let (status, said, runs) = run(&[], &[]);
    assert_eq!(runs, "1\nx11\n", "on Wayland, stopped, then on X11: {said}");
    assert_eq!(status.code(), Some(0), "the second run's status is the run's: {said}");
    assert!(said.contains("win_ter: the game was stopped (Ctrl+C), "), "{said}");
    assert!(said.contains(" s after it started, on Wayland\n"), "{said}");

    let (status, said, runs) = run(&["--xwayland"], &["hang"]);
    assert_eq!(runs, "x11\n", "{said}");
    assert_eq!(status.signal(), Some(libc::SIGINT), "Ctrl+C stops a run on X11: {said}");
    let _ = std::fs::remove_dir_all(&home);
}

/// `--dry-run` prints the sandbox's command and runs nothing, the .exe and a Proton named from
/// another folder in it whole — a Proton named by its script, too, is its folder; what isn't a
/// game, or names no Proton here, is refused before anything runs.
#[test]
fn a_dry_run_says_what_would_run_and_what_cant_is_refused() {
    let home = scratch_home("dry_run");
    let (game, proton) = (home.join("game"), home.join("proton"));
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("game.exe"), "MZ").unwrap();
    fake_proton(&proton, "100 stand-in-proton", false, "#!/bin/sh\nexit 0\n");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_win_ter"))
            .args(args)
            .env("HOME", &home)
            .env_remove("WAYLAND_DISPLAY")
            .output()
            .unwrap()
    };
    let (exe, proton) = (game.join("game.exe"), proton.to_str().unwrap().to_string());
    let out =
        run(&["--dry-run", "--no-performance", "--proton", &proton, exe.to_str().unwrap(), "-arg"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let printed = String::from_utf8_lossy(&out.stdout);
    assert!(printed.starts_with("bwrap --die-with-parent --new-session"), "{printed}");
    assert!(printed.contains("--unshare-net") && printed.trim_end().ends_with("-arg"), "{printed}");
    assert!(!home.join("Games").exists(), "a dry run makes nothing");
    let relative = Command::new(env!("CARGO_BIN_EXE_win_ter"))
        .args(["--dry-run", "--no-performance", "--proton", "proton", "game/game.exe"])
        .current_dir(&home)
        .env("HOME", &home)
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .unwrap();
    let whole = |path: &Path| std::fs::canonicalize(path).unwrap().display().to_string();
    let ran = format!(" sh {} {}", whole(Path::new(&proton)), whole(&exe));
    assert!(
        String::from_utf8_lossy(&relative.stdout).contains(&ran),
        "paths named from a folder run whole: {relative:?}"
    );
    let by_folder =
        run(&["--dry-run", "--no-performance", "--proton", &proton, game.to_str().unwrap()]);
    assert!(by_folder.status.success(), "{}", String::from_utf8_lossy(&by_folder.stderr));
    assert!(
        String::from_utf8_lossy(&by_folder.stdout).trim_end().ends_with("/game/game.exe"),
        "a folder with one .exe runs it: {by_folder:?}"
    );
    let script = format!("{proton}/proton");
    let by_script =
        run(&["--dry-run", "--no-performance", "--proton", &script, exe.to_str().unwrap()]);
    assert!(by_script.status.success(), "{}", String::from_utf8_lossy(&by_script.stderr));
    assert!(
        String::from_utf8_lossy(&by_script.stdout)
            .contains(&format!(" sh {} ", whole(Path::new(&proton)))),
        "a Proton named by its script runs from its folder: {by_script:?}"
    );

    let missing = run(&["--proton", &proton, "/no/such/game.exe"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("win_ter: /no/such/game.exe is no file"),
        "{missing:?}"
    );
    let unknown = run(&["--proton", "no-such-proton-anywhere", exe.to_str().unwrap()]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&unknown.stderr).contains("no Proton here is called that"),
        "{unknown:?}"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// A Proton older than the one that last ran the game's prefix would set the prefix up afresh, its
/// registry included: a dry run says a run asks first, and with no terminal to ask on, nothing
/// runs and the prefix stays as it was. As new a Proton runs the game unasked.
#[test]
fn a_proton_older_than_the_one_that_last_ran_the_prefix_runs_nothing_unasked() {
    let home = scratch_home("older_proton");
    let (game, proton, prefix) = (home.join("game"), home.join("proton"), home.join("prefix"));
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("game.exe"), "MZ").unwrap();
    std::fs::create_dir_all(&prefix).unwrap();
    std::fs::write(prefix.join("version"), "12.0-100\n").unwrap();
    // Where it runs, the stand-in leaves a mark in the prefix, which the sandbox lets it write to.
    let script =
        "#!/bin/sh\nCURRENT_PREFIX_VERSION=\"11.0-100\"\ntouch \"$STEAM_COMPAT_DATA_PATH/ran\"\n";
    fake_proton(&proton, "100 stand-in-proton", false, script);
    let run = |dry: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_win_ter"));
        if dry {
            command.arg("--dry-run");
        }
        command
            .args(["--no-performance", "--proton-prefix-dir"])
            .arg(&prefix)
            .arg("--proton")
            .arg(&proton)
            .arg(game.join("game.exe"))
            .env("HOME", &home)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .output()
            .unwrap()
    };
    let dry = run(true);
    let said = String::from_utf8_lossy(&dry.stderr);
    assert!(dry.status.success(), "{said}");
    assert!(
        said.contains("(11.0-100) is older than the Proton that last ran this prefix (12.0-100)")
            && said.contains("a run asks first"),
        "{said}"
    );
    let unasked = run(false);
    let said = String::from_utf8_lossy(&unasked.stderr);
    assert_eq!(unasked.status.code(), Some(1), "{said}");
    assert!(said.contains("with no terminal to ask whether to go ahead, nothing ran"), "{said}");
    assert!(!prefix.join("ran").exists(), "Proton never ran");
    assert_eq!(std::fs::read_to_string(prefix.join("version")).unwrap(), "12.0-100\n");
    if sandboxes() {
        std::fs::write(prefix.join("version"), "11.0-100\n").unwrap();
        let same = run(false);
        assert!(same.status.success(), "{}", String::from_utf8_lossy(&same.stderr));
        assert!(prefix.join("ran").exists(), "as new a Proton runs the game unasked");
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// No folder the game sees may be, or hold, the user's own folders: an .exe right in the home, or
/// right in Downloads, is refused, as are `--allow-read`, `--allow-write` and
/// `--proton-prefix-dir` of such a folder; a game in a folder of its own inside Downloads is fine.
/// Nothing runs either way (dry runs).
#[test]
fn folders_too_broad_for_the_game_to_see_are_refused() {
    let home = scratch_home("broad");
    let proton = home.join("protons/stand-in");
    fake_proton(&proton, "100 stand-in-proton", false, "#!/bin/sh\nexit 0\n");
    for exe in ["loose.exe", "Downloads/setup.exe", "Downloads/Some Game/game.exe"] {
        std::fs::create_dir_all(home.join(exe).parent().unwrap()).unwrap();
        std::fs::write(home.join(exe), "MZ").unwrap();
    }
    let run = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_win_ter"));
        command
            .args(["--dry-run", "--no-performance", "--proton"])
            .arg(&proton)
            .args(args)
            .env("HOME", &home);
        for key in [
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
            "WAYLAND_DISPLAY",
        ] {
            command.env_remove(key);
        }
        command.output().unwrap()
    };
    let path = |relative: &str| home.join(relative).to_str().unwrap().to_string();
    let refused = |args: &[&str], said: &str| {
        let out = run(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(said), "{args:?}: {stderr}");
    };
    refused(
        &[&path("loose.exe")],
        &format!(
            "the game could write to all of its folder, {}, and it is your home folder",
            home.display()
        ),
    );
    refused(
        &[&path("Downloads/setup.exe")],
        "and it is ~/Downloads, one of your own folders (put the .exe in a folder of its own",
    );
    let game = path("Downloads/Some Game/game.exe");
    refused(
        &["--allow-write", home.to_str().unwrap(), &game],
        &format!("--allow-write {}: the game could write to all of it", home.display()),
    );
    refused(
        &["--allow-read", &path("Downloads"), &game],
        "the game could read all of it, and it is ~/Downloads, one of your own folders",
    );
    refused(
        &["--proton-prefix-dir", &path("Documents"), &game],
        "it is ~/Documents, one of your own folders",
    );
    let fine = run(&[&game]);
    assert!(fine.status.success(), "{}", String::from_utf8_lossy(&fine.stderr));
    let _ = std::fs::remove_dir_all(&home);
}

/// `--proton-continue-prefix` runs the game on the prefix Steam made for its .exe, where it is,
/// and `--proton-copy-prefix` on a copy of it in the game's own folder — which a dry run only says
/// it would make. Refused: copying where the game's own folder is already there; either, where no
/// launcher has a prefix for the .exe, or where several have and their menu can't show (stderr is
/// no terminal here), every one named; and either beside --proton-prefix-dir, or both together.
#[test]
fn a_run_goes_on_from_the_prefix_steam_made_or_says_why_not() {
    let (home, exe, steams, proton) = home_with_steam_prefix("past_prefix");
    fake_proton(&proton, "100 stand-in-proton", false, "#!/bin/sh\nexit 0\n");
    let run = |exe: &Path, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_win_ter"))
            .args(["--dry-run", "--no-performance", "--proton"])
            .arg(&proton)
            .args(args)
            .arg(exe)
            .env("HOME", &home)
            .env_remove("WAYLAND_DISPLAY")
            .output()
            .unwrap()
    };
    let printed = |out: &Output| String::from_utf8_lossy(&out.stdout).into_owned();
    let said = |out: &Output| String::from_utf8_lossy(&out.stderr).into_owned();

    let continued = run(&exe, &["--proton-continue-prefix"]);
    assert!(continued.status.success(), "{}", said(&continued));
    assert!(
        printed(&continued).contains(&format!("STEAM_COMPAT_DATA_PATH {} ", steams.display())),
        "{}",
        printed(&continued)
    );

    let owned = home.join("Games/manual_run_proton_prefixes");
    let taken = run(&exe, &["--proton-copy-prefix"]);
    assert!(taken.status.success(), "{}", said(&taken));
    assert!(
        said(&taken).contains(&format!(
            "would copy Steam's prefix for itchio-Cirno-ice-shave ({}) into {}/ice-",
            steams.display(),
            owned.display()
        )),
        "{}",
        said(&taken)
    );
    assert!(
        printed(&taken).contains(&format!("STEAM_COMPAT_DATA_PATH {}/ice-", owned.display())),
        "{}",
        printed(&taken)
    );
    assert!(!home.join("Games").exists(), "a dry run copies nothing");

    let mine = said(&taken)
        .lines()
        .find_map(|line| line.split(" into ").nth(1)?.strip_suffix(" first"))
        .map(PathBuf::from)
        .expect("the dry run names the game's own folder");
    std::fs::create_dir_all(&mine).unwrap();
    let there = run(&exe, &["--proton-copy-prefix"]);
    assert_eq!(there.status.code(), Some(1));
    assert!(
        said(&there).contains(&format!(
            "{} is already there: the game has a prefix of its own",
            mine.display()
        )),
        "{}",
        said(&there)
    );
    std::fs::remove_dir_all(home.join("Games")).unwrap();

    std::fs::write(home.join("games/ice/Other.exe"), "MZ").unwrap();
    for flag in ["--proton-continue-prefix", "--proton-copy-prefix"] {
        let none = run(&home.join("games/ice/Other.exe"), &[flag]);
        assert_eq!(none.status.code(), Some(1), "{flag}");
        assert!(
            said(&none).contains("no launcher here has a prefix for")
                && said(&none).contains("(looked in: Steam)"),
            "{flag}: {}",
            said(&none)
        );
    }

    let again = steams.with_file_name("3000000001");
    std::fs::create_dir_all(again.join("pfx")).unwrap();
    let both = shortcuts_vdf(&[
        (3_640_112_877, "itchio-Cirno-ice-shave", &exe),
        (3_000_000_001, "Ice, again", &exe),
    ]);
    std::fs::write(home.join(".local/share/Steam/userdata/76197245/config/shortcuts.vdf"), both)
        .unwrap();
    for flag in ["--proton-continue-prefix", "--proton-copy-prefix"] {
        let several = run(&exe, &[flag]);
        assert_eq!(several.status.code(), Some(1), "{flag}");
        let said = said(&several);
        assert!(
            said.contains("more than one prefix was made for")
                && said.contains("the menu to pick one can't show"),
            "{flag}: {said}"
        );
        assert!(
            said.contains(&format!(
                "Steam's prefix for itchio-Cirno-ice-shave ({})",
                steams.display()
            )),
            "{flag}: {said}"
        );
        assert!(
            said.contains(&format!("Steam's prefix for Ice, again ({})", again.display())),
            "{flag}: {said}"
        );
    }

    for clash in [
        &["--proton-continue-prefix", "--proton-prefix-dir", "/somewhere"][..],
        &["--proton-copy-prefix", "--proton-prefix-dir", "/somewhere"],
        &["--proton-continue-prefix", "--proton-copy-prefix"],
    ] {
        assert_eq!(run(&exe, clash).status.code(), Some(2), "{clash:?}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// `--proton-copy-prefix` for real: the prefix Steam made is copied into the game's own folder, its
/// source left as it was, and the game runs on the copy.
#[test]
fn taking_over_the_prefix_steam_made_runs_the_game_on_a_copy() {
    if !sandboxes() {
        return;
    }
    let (home, exe, steams, proton) = home_with_steam_prefix("copy_prefix");
    let report = home.join("games/ice/report");
    let script = format!(
        "#!/bin/sh\n{{ echo \"data=$STEAM_COMPAT_DATA_PATH\"; cat \"$STEAM_COMPAT_DATA_PATH/pfx/marker\"; }} > '{}'\n",
        report.display()
    );
    fake_proton(&proton, "100 stand-in-proton", false, &script);
    let out = Command::new(env!("CARGO_BIN_EXE_win_ter"))
        .args(["--no-performance", "--proton-copy-prefix", "--proton"])
        .arg(&proton)
        .arg(&exe)
        .env("HOME", &home)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .output()
        .expect("run win_ter");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    assert!(said.contains("win_ter: copying Steam's prefix for itchio-Cirno-ice-shave"), "{said}");
    let owned: Vec<PathBuf> = std::fs::read_dir(home.join("Games/manual_run_proton_prefixes"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(owned.len(), 1, "only the game's own folder, nothing left beside it: {owned:?}");
    assert_eq!(
        std::fs::read_to_string(&report).unwrap(),
        format!("data={}\nSteam's", owned[0].display()),
        "the game ran on the copy"
    );
    assert_eq!(std::fs::read_to_string(owned[0].join("pfx/marker")).unwrap(), "Steam's");
    assert_eq!(
        std::fs::read_to_string(steams.join("pfx/marker")).unwrap(),
        "Steam's",
        "the source stays"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// On a computer with no Proton at all — made so here by hiding the system's, in an outer
/// bubblewrap, and giving the run an empty home — the run says what to install, and runs nothing.
#[test]
fn with_no_proton_at_all_the_run_says_what_to_install() {
    if !sandboxes() {
        return;
    }
    let home = scratch_home("no_proton");
    std::fs::create_dir_all(home.join("game")).unwrap();
    std::fs::write(home.join("game/game.exe"), "MZ").unwrap();
    let hidden = ["/usr/share/steam", "/usr/local/share/steam"]
        .into_iter()
        .filter(|dir| Path::new(dir).exists());
    let out = Command::new("bwrap")
        .args(["--dev-bind", "/", "/"])
        .args(hidden.flat_map(|dir| ["--tmpfs", dir]))
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_win_ter"))
        .arg("--no-performance")
        .arg(home.join("game/game.exe"))
        .env("HOME", &home)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .output()
        .expect("run bwrap");
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(
        said.contains("win_ter: there's no Proton on this computer (Steam installs Valve's"),
        "{said}"
    );
    assert!(!home.join("Games").exists(), "nothing made for a run that can't happen");
    let _ = std::fs::remove_dir_all(&home);
}

/// A web game in `game`: its page, and a stand-in browser beside it — where the sandbox shows it,
/// as it shows the system's — a bash script whose body is `body`. Its path.
fn web_game(game: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(game).unwrap();
    std::fs::write(game.join("index.html"), "<!doctype html><title>stand-in</title>").unwrap();
    let browser = game.join("browser.sh");
    std::fs::write(&browser, format!("#!/bin/bash\n{body}")).unwrap();
    std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o755)).unwrap();
    browser
}

/// A web game runs in the same sandbox, tried here with a stand-in browser: a script that reports
/// what it was given and what it sees, and what the server inside answers it. It gets the game's
/// own profile, under ~/Games/manual_run_web_profiles, and the page's address; the server sends
/// the page with the isolation headers; the browser's home is in the game's own folder, writable,
/// and the game's folder is only read; no network but the loopback; nothing of the user's home;
/// the syscall filter in place. The browser's exit status is the run's.
#[test]
fn a_web_game_runs_in_a_browser_served_from_inside_the_sandbox() {
    if !sandboxes() {
        return;
    }
    let home = scratch_home("web");
    let (game, runtime) = (home.join("games/Demon Farm"), home.join("run"));
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::write(home.join("secret.txt"), "the user's own").unwrap();
    std::fs::write(runtime.join("wayland-test"), "").unwrap(); // stands in for the compositor's socket
    let script = format!(
        r#"{{
echo "args=$*"
echo "home=$HOME"
echo "crash_reports=$MOZ_CRASHREPORTER_DISABLE"
echo "wayland=$WAYLAND_DISPLAY ${{PROTON_ENABLE_WAYLAND:-no-proton}}"
echo "interfaces=$(grep -c : /proc/net/dev)"
[ -e '{secret}' ] && echo secret=seen || echo secret=hidden
touch "$(dirname "$0")/written" 2>/dev/null && echo game=writable || echo game=read-only
touch "$HOME/written" && echo home=writable
grep '^Seccomp:' /proc/self/status
url=${{!#}}
exec 3<>/dev/tcp/127.0.0.1/8060
printf 'GET /%s HTTP/1.1\r\nHost: 127.0.0.1:8060\r\n\r\n' "${{url#http://127.0.0.1:8060/}}" >&3
tr -d '\r' <&3
}} > "$HOME/report" 2>&1
exit 5
"#,
        secret = home.join("secret.txt").display(),
    );
    let browser = web_game(&game, &script);
    let out = Command::new(env!("CARGO_BIN_EXE_win_ter"))
        .arg("--no-performance")
        .arg(&game)
        .env("HOME", &home)
        .env("WIN_TER_BROWSER", &browser)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env_remove("DISPLAY")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .expect("run win_ter");
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(5), "the browser's status is the run's: {said}");
    assert!(said.contains("win_ter: browser.sh on Wayland, network off"), "{said}");

    let owned: Vec<PathBuf> = std::fs::read_dir(home.join("Games/manual_run_web_profiles"))
        .expect("the game's own folder is made under ~/Games/manual_run_web_profiles")
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(owned.len(), 1, "{owned:?}");
    let own = &owned[0];
    assert!(own.file_name().unwrap().to_string_lossy().starts_with("Demon Farm-"), "{own:?}");
    assert!(
        own.join("profile/user.js").is_file()
            && own.join("profile/chrome/userChrome.css").is_file()
    );
    assert!(
        !home.join("Games/manual_run_proton_prefixes").exists(),
        "no Wine prefix for a web game"
    );
    let report = std::fs::read_to_string(own.join("home/report")).expect("the stand-in reported");
    let lines: Vec<&str> = report.lines().collect();
    let expected = [
        format!(
            "args=--profile {}/profile --new-instance --name win_ter.Demon_Farm --class win_ter.Demon_Farm http://127.0.0.1:8060/index.html",
            own.display()
        ),
        format!("home={}/home", own.display()),
        "crash_reports=1".to_string(),
        "wayland=wayland-test no-proton".to_string(),
        "interfaces=1".to_string(),
        "secret=hidden".to_string(),
        "game=read-only".to_string(),
        "home=writable".to_string(),
        // The syscall filter (x86-64's) holds the browser.
        format!("Seccomp:\t{}", if cfg!(target_arch = "x86_64") { 2 } else { 0 }),
        "HTTP/1.1 200 OK".to_string(),
    ];
    assert_eq!(lines[..expected.len()], expected, "{report}");
    for header in [
        "Cross-Origin-Opener-Policy: same-origin",
        "Cross-Origin-Embedder-Policy: require-corp",
        "Content-Type: text/html; charset=utf-8",
    ] {
        assert!(lines.contains(&header), "{header} in {report}");
    }
    assert_eq!(lines.last(), Some(&"<!doctype html><title>stand-in</title>"), "{report}");
    assert!(!game.join("written").exists());
    let _ = std::fs::remove_dir_all(&home);
}

/// A web game — its page, or a folder holding one and no .exe — runs in the same sandbox, its
/// folder read-only, served by the running program's first step there; a dry run says so, and
/// makes nothing; given the network, it runs under pasta (or is refused where pasta isn't
/// installed). Refused, saying why, before anything runs: the options for Windows games,
/// arguments; a page in a folder too broad to show; and a game whose browser has its own folder
/// open already.
#[test]
fn a_web_game_runs_in_a_browser_and_what_it_cant_take_is_refused() {
    use std::os::unix::ffi::OsStrExt;
    let home = scratch_home("web_dry_run");
    let game = home.join("games/Demon Farm");
    let browser = web_game(&game, "exit 0\n");
    let run = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_win_ter"));
        command
            .arg("--no-performance")
            .args(args)
            .env("HOME", &home)
            .env("WIN_TER_BROWSER", &browser)
            .env_remove("WAYLAND_DISPLAY");
        for key in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"] {
            command.env_remove(key);
        }
        command.output().unwrap()
    };
    let said = |out: &Output| String::from_utf8_lossy(&out.stderr).into_owned();
    let page = game.join("index.html");
    let checksum = crc32fast::hash(std::fs::canonicalize(&game).unwrap().as_os_str().as_bytes());
    let own = home.join(format!("Games/manual_run_web_profiles/Demon Farm-{checksum:08x}"));
    let quoted = |path: &Path| format!("'{}'", path.display());

    for named in [&game, &page] {
        let out = run(&["--dry-run", named.to_str().unwrap()]);
        assert!(out.status.success(), "{}", said(&out));
        let printed = String::from_utf8_lossy(&out.stdout);
        for seq in [
            format!("--ro-bind {} {}", quoted(&game), quoted(&game)),
            format!("--bind {} {}", quoted(&own), quoted(&own)),
            format!("--chdir {}", quoted(&own.join("home"))),
            "--setenv MOZ_CRASHREPORTER_DISABLE 1".to_string(),
            "--setenv MOZ_REMOTE_SETTINGS_DISABLED 1".to_string(),
            format!(
                "-- /run/win_ter --win-ter-web win_ter {} index.html {} --profile {} --new-instance --name win_ter.Demon_Farm --class win_ter.Demon_Farm",
                quoted(&game),
                quoted(&browser),
                quoted(&own.join("profile"))
            ),
            "--unshare-net".to_string(),
        ] {
            assert!(printed.contains(&seq), "{seq} in {printed}");
        }
        for absent in ["--overlay-src", "STEAM_COMPAT", "WINEPREFIX", "--win-ter-filtered"] {
            assert!(!printed.contains(absent), "{absent} has no place in {printed}");
        }
    }
    assert!(!home.join("Games").exists(), "a dry run makes nothing");

    let networked = run(&["--dry-run", "--network", page.to_str().unwrap()]);
    let has_pasta = Command::new("pasta")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if has_pasta {
        assert!(networked.status.success(), "{}", said(&networked));
        let printed = String::from_utf8_lossy(&networked.stdout);
        assert!(printed.starts_with("pasta --config-net "), "{printed}");
        assert!(printed.contains(" --win-ter-net win_ter "), "{printed}");
        assert!(printed.contains(" bwrap --die-with-parent "), "{printed}");
        assert!(printed.contains(" --unshare-user --uid "), "{printed}");
        assert!(!printed.contains("--unshare-net"), "{printed}");
        let no_lists = "--setenv MOZ_REMOTE_SETTINGS_DISABLED 1";
        assert!(printed.contains(no_lists), "lists fetched given the network: {printed}");
    }
    // Where pasta isn't installed — here, a PATH that has bubblewrap alone.
    let path = std::env::var_os("PATH").unwrap_or_default();
    if let Some(bwrap) =
        std::env::split_paths(&path).map(|dir| dir.join("bwrap")).find(|bwrap| bwrap.is_file())
    {
        let alone = home.join("bwrap-alone");
        std::fs::create_dir_all(&alone).unwrap();
        std::os::unix::fs::symlink(&bwrap, alone.join("bwrap")).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_win_ter"))
            .args(["--no-performance", "--dry-run", "--network"])
            .arg(&page)
            .env("HOME", &home)
            .env("PATH", &alone)
            .env("WIN_TER_BROWSER", &browser)
            .env_remove("WAYLAND_DISPLAY")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(
            said(&out).contains(
                "--network gives the game a network of its own through pasta, which isn't installed"
            ),
            "{}",
            said(&out)
        );
    }
    assert!(!home.join("Games").exists(), "a dry run makes nothing");

    let page = page.to_str().unwrap();
    let mods = home.join("mods");
    std::fs::create_dir_all(&mods).unwrap();
    for (args, why) in [
        (
            vec!["--proton", "cachyos", page],
            "index.html is a web game, which runs in a browser: --proton is for Windows games only".to_string(),
        ),
        (
            vec!["--proton-continue-prefix", "--allow-write", mods.to_str().unwrap(), page],
            "--proton-continue-prefix, --allow-write are for Windows games only (a web game writes nowhere but its own folder, its browser's profile)".to_string(),
        ),
        (
            vec!["--proton-fsr4-dont-unset", page],
            "index.html is a web game, which runs in a browser: --proton-fsr4-dont-unset is for Windows games only".to_string(),
        ),
        (vec![page, "-windowed"], "is a web game, which takes no arguments (given: -windowed)".to_string()),
        (
            vec!["--allow-read", home.to_str().unwrap(), page],
            format!("--allow-read {}: the game could read all of it, and it is your home folder", home.display()),
        ),
    ] {
        let out = run(&args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(said(&out).contains(&why), "{args:?}: {}", said(&out));
    }
    let loose = home.join("Downloads/index.html");
    std::fs::create_dir_all(loose.parent().unwrap()).unwrap();
    std::fs::write(&loose, "").unwrap();
    let out = run(&[loose.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        said(&out).contains("the game could read all of its folder")
            && said(&out).contains("and it is ~/Downloads, one of your own folders (put the game's files in a folder of their own)"),
        "{}",
        said(&out)
    );

    // A browser holding the game's profile, as Firefox locks the one it runs on.
    std::fs::create_dir_all(own.join("profile")).unwrap();
    let lock_file = std::fs::File::create(own.join("profile/.parentlock")).unwrap();
    // SAFETY: an all-zero `flock` is a valid one; `fcntl` reads `lock`, which outlives it.
    let held = unsafe {
        use std::os::fd::AsRawFd;
        let mut lock: libc::flock = std::mem::zeroed();
        lock.l_type = libc::F_WRLCK as libc::c_short;
        lock.l_whence = libc::SEEK_SET as libc::c_short;
        libc::fcntl(lock_file.as_raw_fd(), libc::F_OFD_SETLK, &mut lock)
    };
    assert_eq!(held, 0);
    let out = run(&["--dry-run", page]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        said(&out).contains(&format!(
            "is running already: a browser has its own folder, {}, open",
            own.display()
        )),
        "{}",
        said(&out)
    );
    drop(lock_file);
    assert!(run(&["--dry-run", page]).status.success(), "free again once the browser is gone");
    let _ = std::fs::remove_dir_all(&home);
}
