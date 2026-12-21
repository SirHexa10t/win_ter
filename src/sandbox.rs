//! The sandbox: bubblewrap's arguments for one run ([`bwrap_args`]), from what the run puts
//! together ([`Plan`]) and what this computer has to show ([`Host`]), and the sandbox's first step
//! ([`serve_filtered_if_asked`]) — the running program started again inside it, which sets the
//! syscall filter in place before Proton starts, or before it serves a web game to a browser.
//! For a game given the network, it's started under pasta too, before bubblewrap, to keep the
//! game off this computer and the local network ([`lan`]).
//!
//! The sandbox is the same for both kinds of game; what differs ([`Runner`]) is what runs in it,
//! and whether the game's folder is writable: a Windows game's is, a web game's is only read.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::prefix::PFX_DIR;
use crate::{lan, proton, seccomp, web};

/// What one run puts together: what its lines are signed with, what runs the game, the game's
/// folder, its own folder, the folders allowed it, and whether it gets the network and Wayland.
pub(crate) struct Plan<'a> {
    pub(crate) name: &'a str,
    pub(crate) runner: Runner<'a>,
    /// The game's folder: the .exe's, which a Windows game may write to; or the page's, which a
    /// web game's browser only reads.
    pub(crate) game_dir: &'a Path,
    /// The game's own folder, with the home it sees: a Windows game's Wine prefix, or a web game's
    /// browser profile — where each keeps its saves.
    pub(crate) own_folder: &'a Path,
    /// The folders allowed it, read-only (`--allow-read`).
    pub(crate) allow_read: &'a [PathBuf],
    /// The folders allowed it, read-write (`--allow-write`).
    pub(crate) allow_write: &'a [PathBuf],
    pub(crate) network: bool,
    /// Given the network, whether the game may reach the local network too (`--network-lan`):
    /// this computer's own addresses stay out of its reach either way ([`lan::blocked`]).
    pub(crate) lan: bool,
    pub(crate) wayland: bool,
}

/// What runs the game in the sandbox.
pub(crate) enum Runner<'a> {
    /// Proton, from its folder, running a Windows game's .exe with the game's arguments; with
    /// `keep_fsr4`, leaving proton-cachyos's FSR4 upgrade as it is ([`proton::FSR4_SWITCH`]).
    Proton { proton: &'a Path, exe: &'a Path, game_args: &'a [String], keep_fsr4: bool },
    /// A browser, run by the sandbox's first step, which serves the game's folder to it first
    /// ([`web::serve_and_browse`]); `page` is the game's page, in its folder.
    Web { browser: &'a Path, page: &'a Path },
}

/// What of this computer the sandbox shows the game, found by [`Host::here`]; apart from the
/// sandbox's arguments, so those can be built, and tested, for any computer.
#[derive(Debug, Default)]
pub(crate) struct Host {
    /// The top-level system folders shown read-only, each with its link's target where it is a
    /// link (`/bin` → `usr/bin`, as on merged-`/usr` systems).
    pub(crate) system: Vec<(PathBuf, Option<PathBuf>)>,
    /// The device nodes a game uses: GPUs, controllers, sound, and ntsync, Wine's fast sync.
    pub(crate) devices: Vec<PathBuf>,
    /// The user's runtime folder (`XDG_RUNTIME_DIR`), holding the display and sound sockets.
    pub(crate) runtime_dir: Option<PathBuf>,
    /// The Wayland display: its name as `WAYLAND_DISPLAY` gives it, and its socket.
    pub(crate) wayland: Option<(String, PathBuf)>,
    /// The X display (`DISPLAY`), and its authority file (`XAUTHORITY`) where there is one.
    pub(crate) x11: Option<(String, Option<PathBuf>)>,
    /// The sound servers' sockets: PipeWire's and PulseAudio's.
    pub(crate) sound: Vec<PathBuf>,
    /// udev's device database, through which controllers are found.
    pub(crate) udev: Option<PathBuf>,
    /// Name lookups, for a game given the network: the sandbox's own resolv.conf, here
    /// ([`write_resolv_conf`]), and where `/etc/resolv.conf` leads (its links followed), where the
    /// sandbox shows it instead. None where this computer has no resolv.conf.
    pub(crate) resolver: Option<(PathBuf, PathBuf)>,
    /// `ip`, from iproute2, which sets the rules that keep a game given the network off this
    /// computer and the local network ([`lan::keep_off`]); None where it isn't found.
    pub(crate) ip: Option<PathBuf>,
    /// This computer's own networks and addresses, as it is on now ([`lan::Own`]).
    pub(crate) own: lan::Own,
    /// The user's ids (uid, gid), which the game keeps in the sandbox: given the network,
    /// bubblewrap starts as root of pasta's user namespace ([`command`]), and would make it root.
    pub(crate) ids: (u32, u32),
    /// The environment a game takes along: locale, timezone, and what tunes Proton and the graphics
    /// stack ([`passed_along`]).
    pub(crate) env: Vec<(String, OsString)>,
    /// Whether this bubblewrap lays a throwaway layer over a folder (`--tmp-overlay`, from version
    /// 0.8), so a Proton that writes into its own folder can, without changing it.
    pub(crate) overlays: bool,
    /// Whether this bubblewrap can keep the sandbox from making user namespaces of its own
    /// (`--disable-userns`): from version 0.8, and only where it isn't installed setuid.
    pub(crate) userns_locked: bool,
    /// The running program, put in the sandbox as its first step ([`serve_filtered_if_asked`]):
    /// to set the syscall filter in place, and for a web game, to serve it to the browser.
    pub(crate) program: Option<PathBuf>,
    /// Whether there's a syscall filter for this architecture ([`seccomp::program`]).
    pub(crate) filter: bool,
}

impl Host {
    /// This computer, as the running user's session sees it.
    pub(crate) fn here() -> Self {
        let system = SYSTEM_DIRS
            .iter()
            .map(Path::new)
            .filter(|dir| dir.exists())
            .map(|dir| (dir.to_path_buf(), std::fs::read_link(dir).ok()))
            .collect();
        let mut devices: Vec<PathBuf> =
            DEVICES.iter().map(PathBuf::from).filter(|device| device.exists()).collect();
        if let Ok(entries) = std::fs::read_dir("/dev") {
            let numbered = |entry: &std::fs::DirEntry| {
                let name = entry.file_name();
                NUMBERED_DEVICES.iter().any(|kind| name.to_string_lossy().starts_with(kind))
            };
            let mut found: Vec<PathBuf> =
                entries.filter_map(Result::ok).filter(numbered).map(|entry| entry.path()).collect();
            found.sort();
            devices.extend(found);
        }
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute() && dir.is_dir());
        let wayland = std::env::var("WAYLAND_DISPLAY")
            .ok()
            .filter(|name| !name.is_empty())
            .and_then(|name| {
                let socket = match Path::new(&name).is_absolute() {
                    true => PathBuf::from(&name),
                    false => runtime_dir.as_ref()?.join(&name),
                };
                socket.exists().then_some((name, socket))
            });
        let x11 =
            std::env::var("DISPLAY").ok().filter(|display| !display.is_empty()).map(|display| {
                let authority =
                    std::env::var_os("XAUTHORITY").map(PathBuf::from).filter(|file| file.is_file());
                (display, authority)
            });
        let sound = runtime_dir
            .iter()
            .flat_map(|dir| SOUND_SOCKETS.iter().map(move |socket| dir.join(socket)))
            .filter(|socket| socket.exists())
            .collect();
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .unwrap_or_else(|| crate::home().join(".cache"));
        let resolver = std::fs::canonicalize("/etc/resolv.conf")
            .ok()
            .filter(|target| target.is_file())
            .map(|target| (cache.join(RESOLV_CONF_HERE), target));
        // SAFETY: getuid and getgid take nothing, and can't fail.
        let ids = unsafe { (libc::getuid(), libc::getgid()) };
        let env = std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value)))
            .filter(|(key, _)| passed_along(key))
            .collect();
        let from_0_8 = stdout_of("bwrap", &["--version"]).is_some_and(|version| from_0_8(&version));
        Host {
            system,
            devices,
            runtime_dir,
            wayland,
            x11,
            sound,
            udev: Some(PathBuf::from("/run/udev")).filter(|udev| udev.is_dir()),
            resolver,
            ip: path_hits("ip")
                .into_iter()
                .chain(SBIN_DIRS.iter().map(|dir| Path::new(dir).join("ip")))
                .find(|ip| executable(ip)),
            own: lan::Own::here(),
            ids,
            env,
            overlays: from_0_8,
            userns_locked: from_0_8 && !setuid("bwrap"),
            program: std::env::current_exe().ok(),
            filter: seccomp::program(std::env::consts::ARCH).is_some(),
        }
    }
}

/// Whether the bubblewrap whose `--version` says `version` is 0.8 or later, which brought
/// throwaway overlays and `--disable-userns`.
fn from_0_8(version: &str) -> bool {
    let last = version.split_whitespace().last().unwrap_or("");
    let numbers: Vec<u32> = last.split('.').map_while(|part| part.parse().ok()).collect();
    matches!(numbers.as_slice(), [major, minor, ..] if (*major, *minor) >= (0, 8))
}

/// Whether `program`, as `PATH` finds it, is installed setuid.
fn setuid(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path_hits(program)
        .first()
        .and_then(|path| std::fs::metadata(path).ok())
        .is_some_and(|meta| meta.permissions().mode() & 0o4000 != 0)
}

/// Every executable `program` on `PATH`, in its order.
pub(crate) fn path_hits(program: &str) -> Vec<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .filter(|file| executable(file))
        .collect()
}

/// Whether `file` is a file that can be run.
fn executable(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(file)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Whether `program` is on `PATH`.
pub(crate) fn on_path(program: &str) -> bool {
    !path_hits(program).is_empty()
}

/// What `program` run with `args` prints, where it runs and succeeds.
fn stdout_of(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The sandbox's first step: the running program started again inside it, which sets the syscall
/// filter in place ([`seccomp`]), then goes on as it was started. As
/// `PROGRAM --win-ter-filtered NAME COMMAND ARGS…`, it becomes COMMAND — Proton's run, which the
/// filter then holds for good. As `PROGRAM --win-ter-web NAME …`, it serves a web game to the
/// browser it runs (`web::serve_and_browse`), the filter holding both; this one is started where
/// there's no filter for the architecture too, and goes without. NAME is what its lines are signed
/// with. Returns `false` straight away where this process wasn't started as that step; never
/// returns otherwise. A filter that can't be set ends the process there, so that no game runs
/// unfiltered where a filter was meant.
///
/// For a game given the network, it's started under pasta too, before bubblewrap, as
/// `PROGRAM --win-ter-net NAME IP NETS COMMAND ARGS…`: it sets the rules that keep the game off
/// NETS, this computer's addresses and the local network, then becomes COMMAND, bubblewrap.
///
/// A program embedding this crate hands its process to this before anything else.
pub fn serve_filtered_if_asked() -> bool {
    use std::os::unix::process::CommandExt;
    let mut args = std::env::args_os().skip(1);
    let web = match args.next() {
        Some(marker) if marker == NET_MARKER => keep_off_then_run(args),
        Some(marker) if marker == FILTERED_MARKER => false,
        Some(marker) if marker == WEB_MARKER => true,
        _ => return false,
    };
    let name = args.next().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    if web {
        if seccomp::program(std::env::consts::ARCH).is_some() {
            filter_or_end(&name);
        }
        web::serve_and_browse(&name, args);
    }
    let Some(command) = args.next() else {
        eprintln!("{name}: the sandbox was given nothing to run");
        std::process::exit(127);
    };
    filter_or_end(&name);
    let err = Command::new(&command).args(args).exec();
    eprintln!("{name}: couldn't start {}: {err}", command.to_string_lossy());
    std::process::exit(127);
}

/// Set the syscall filter in place for this process and all it starts, or end the process saying
/// why not, signed with `name`.
fn filter_or_end(name: &str) {
    let arch = std::env::consts::ARCH;
    let filter = seccomp::program(arch)
        .ok_or_else(|| std::io::Error::other(format!("there's none for {arch}")));
    if let Err(err) = filter.and_then(|filter| seccomp::install(&filter)) {
        eprintln!("{name}: couldn't set the syscall filter in place: {err}");
        std::process::exit(127);
    }
}

/// The step under pasta, after its marker ([`NET_MARKER`]): `NAME IP NETS COMMAND ARGS…`. The
/// rules that keep this network namespace off NETS, by commas, set by IP ([`lan::keep_off`]), then
/// COMMAND, bubblewrap. Rules that can't be set end the process there, saying why, signed with
/// NAME, so that no game reaches what it was meant kept off.
fn keep_off_then_run(mut args: impl Iterator<Item = OsString>) -> ! {
    use std::os::unix::process::CommandExt;
    let name = args.next().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let ip = PathBuf::from(args.next().unwrap_or_default());
    let listed = args.next().unwrap_or_default();
    let nets: Option<Vec<lan::Net>> = listed
        .to_string_lossy()
        .split(',')
        .filter(|net| !net.is_empty())
        .map(lan::Net::parse)
        .collect();
    let kept = match nets {
        Some(nets) => lan::keep_off(&ip, &nets, DNS_ADDRESS),
        None => Err(format!("{} isn't a list of networks", listed.to_string_lossy())),
    };
    if let Err(err) = kept {
        eprintln!("{name}: couldn't keep the game off this computer and the local network: {err}");
        std::process::exit(127);
    }
    let Some(command) = args.next() else {
        eprintln!("{name}: the sandbox was given nothing to run");
        std::process::exit(127);
    };
    let err = Command::new(&command).args(args).exec();
    eprintln!("{name}: couldn't start {}: {err}", command.to_string_lossy());
    std::process::exit(127);
}

/// The sandbox's command: `bwrap` with its arguments ([`bwrap_args`]); for a game given the
/// network, under pasta ([`PASTA_ARGS`]), which gives it a network of its own, in the namespace
/// bubblewrap would otherwise make to cut it off — bubblewrap started there by the running
/// program, which keeps the game off this computer and the local network first ([`net_step`]).
pub(crate) fn command(plan: &Plan, host: &Host) -> Vec<OsString> {
    let mut command: Vec<OsString> = Vec::new();
    if plan.network {
        command.push(PASTA.into());
        command.extend(PASTA_ARGS.iter().map(OsString::from));
        command.push("--".into());
        command.extend(net_step(plan, host));
    }
    command.push("bwrap".into());
    command.extend(bwrap_args(plan, host));
    command
}

/// For a game given the network, the step under pasta that keeps it off what it mustn't reach
/// ([`lan::blocked`]) before bubblewrap starts: `PROGRAM --win-ter-net NAME IP NETS`, NETS by
/// commas ([`keep_off_then_run`]). Nothing where there's nothing to keep it off; nor where there's
/// no program or `ip` to do it — a run the command line refuses before it gets here.
fn net_step(plan: &Plan, host: &Host) -> Vec<OsString> {
    let blocked = lan::blocked(&host.own, plan.lan);
    let (Some(program), Some(ip)) = (&host.program, &host.ip) else { return Vec::new() };
    if blocked.is_empty() {
        return Vec::new();
    }
    let nets: Vec<String> = blocked.iter().map(lan::Net::to_string).collect();
    vec![program.into(), NET_MARKER.into(), plan.name.into(), ip.into(), nets.join(",").into()]
}

/// Write the sandbox's own resolv.conf at `file` ([`Host::resolver`]), unless it's there as it
/// should be: name lookups sent to pasta's [`DNS_ADDRESS`]. Written beside it, then moved over it,
/// so that a run starting meanwhile never reads it half-written.
pub(crate) fn write_resolv_conf(file: &Path) -> Result<(), String> {
    let text = format!(
        "# Written by win_ter for a game given the network; changes here are lost. Its name lookups\n# go to pasta, which passes them on to this computer's own resolver.\nnameserver {DNS_ADDRESS}\n"
    );
    if std::fs::read_to_string(file).is_ok_and(|known| known == text) {
        return Ok(());
    }
    let couldnt = |err: std::io::Error| format!("couldn't write {}: {err}", file.display());
    std::fs::create_dir_all(file.parent().unwrap_or(Path::new("/"))).map_err(couldnt)?;
    let mut fresh = file.as_os_str().to_owned();
    fresh.push(format!(".{}", std::process::id()));
    let written = std::fs::write(&fresh, text).and_then(|()| std::fs::rename(&fresh, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
    written.map_err(couldnt)
}

/// The sandbox's arguments for `bwrap`, ending with what it runs. A namespace of its own for
/// everything, the network's included unless the game gets it (pasta's then: [`command`]), and
/// IPC's unless it runs on X11, whose shared memory would be cut off; the user's, in which no more
/// can be made, where bubblewrap can see to that — and under pasta, where bubblewrap starts as
/// root of pasta's namespace, with every capability in it, one that makes the game the user again,
/// with none. The system read-only, as it is here, with the sandbox's own resolv.conf for a game
/// given the network; devices, the display's and sound's sockets. For a Windows game, Proton under a throwaway layer (read-only, where
/// bubblewrap has no such layers), and the game's folder read-write; for a web game, its folder
/// read-only. The folders allowed it, read-only and read-write as allowed, and its own folder
/// read-write. A new session, so the game can't type into the terminal, and the sandbox goes when
/// its starter does. Then a clean environment, and, set going by the running program, which sets
/// the syscall filter in place first ([`serve_filtered_if_asked`]) where there's a filter for this
/// architecture: [`RUN_SCRIPT`], in the .exe's folder; or the server and the browser, in the home
/// the game sees.
pub(crate) fn bwrap_args(plan: &Plan, host: &Host) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    let mut add = |words: &[&OsStr]| args.extend(words.iter().map(|word| word.to_os_string()));
    let namespaces = ["--die-with-parent", "--new-session", "--unshare-pid", "--unshare-uts"];
    add(&namespaces.map(OsStr::new));
    add(&["--unshare-cgroup-try".as_ref()]);
    if plan.network {
        let (uid, gid) = (host.ids.0.to_string(), host.ids.1.to_string());
        let user = ["--unshare-user", "--uid", &uid, "--gid", &gid, "--cap-drop", "ALL"];
        add(&user.map(OsStr::new));
    } else if host.userns_locked {
        add(&["--unshare-user".as_ref()]);
    }
    if host.userns_locked {
        add(&["--disable-userns".as_ref()]);
    }
    if plan.wayland {
        add(&["--unshare-ipc".as_ref()]);
    }
    if !plan.network {
        add(&["--unshare-net".as_ref()]);
    }
    for (dir, link) in &host.system {
        match link {
            Some(target) => add(&["--symlink".as_ref(), target.as_os_str(), dir.as_os_str()]),
            None => add(&["--ro-bind".as_ref(), dir.as_os_str(), dir.as_os_str()]),
        }
    }
    add(&["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"].map(OsStr::new));
    // Given the network, name lookups go to pasta, which passes them on to this computer's own
    // resolver: where /etc/resolv.conf leads, the sandbox's own says so.
    if let Some((own, there)) = host.resolver.as_ref().filter(|_| plan.network) {
        add(&["--ro-bind".as_ref(), own.as_os_str(), there.as_os_str()]);
    }
    for device in &host.devices {
        add(&["--dev-bind".as_ref(), device.as_os_str(), device.as_os_str()]);
    }
    let read_only =
        |path: &Path| -> [OsString; 3] { ["--ro-bind".into(), path.into(), path.into()] };
    let mut shown: Vec<&Path> = host.udev.iter().map(PathBuf::as_path).collect();
    if let Some(runtime) = &host.runtime_dir {
        add(&["--perms".as_ref(), "0700".as_ref(), "--dir".as_ref(), runtime.as_os_str()]);
    }
    match (&host.wayland, &host.x11) {
        (Some((_, socket)), _) if plan.wayland => shown.push(socket),
        (_, Some((_, authority))) if !plan.wayland => {
            shown.push(Path::new(X11_SOCKETS));
            shown.extend(authority.as_deref());
        }
        _ => {}
    }
    shown.extend(host.sound.iter().map(PathBuf::as_path));
    for path in shown {
        args.extend(read_only(path));
    }
    // Valve's Protons write into their own folder (a lock, fixes after Steam's updates, their
    // default prefix): given a throwaway layer, they can, and what they write goes with the
    // sandbox. Never the folder itself: a game that changed Proton would reach every game it runs,
    // the unsandboxed ones too.
    if let Runner::Proton { proton, .. } = plan.runner {
        match host.overlays {
            true => {
                args.extend(["--overlay-src".into(), proton.into()]);
                args.extend(["--tmp-overlay".into(), proton.into()]);
            }
            false => args.extend(read_only(proton)),
        }
    }
    // The running program goes in as the first step where there's a filter to set, and always
    // for a web game, whose server it is.
    let step = match plan.runner {
        Runner::Proton { .. } => host.program.as_ref().filter(|_| host.filter),
        Runner::Web { .. } => host.program.as_ref(),
    };
    if let Some(program) = step {
        args.extend(["--ro-bind".into(), program.into(), PROGRAM_IN_SANDBOX.into()]);
    }
    let game_dir = match plan.runner {
        Runner::Proton { .. } => "--bind",
        Runner::Web { .. } => "--ro-bind",
    };
    args.extend([game_dir.into(), plan.game_dir.into(), plan.game_dir.into()]);
    for dir in plan.allow_read {
        args.extend(read_only(dir));
    }
    for dir in plan.allow_write.iter().map(PathBuf::as_path).chain([plan.own_folder]) {
        args.extend(["--bind".into(), dir.into(), dir.into()]);
    }
    let workdir = match plan.runner {
        Runner::Proton { exe, .. } => exe.parent().unwrap_or(plan.game_dir).to_path_buf(),
        Runner::Web { .. } => plan.own_folder.join(HOME_DIR),
    };
    args.extend(["--chdir".into(), workdir.into()]);
    args.push("--clearenv".into());
    for (key, value) in sandbox_env(plan, host) {
        args.extend(["--setenv".into(), key.into(), value]);
    }
    args.push("--".into());
    match plan.runner {
        Runner::Proton { proton, exe, game_args, .. } => {
            if step.is_some() {
                args.extend([PROGRAM_IN_SANDBOX.into(), FILTERED_MARKER.into(), plan.name.into()]);
            }
            args.extend(["/bin/sh".into(), "-c".into(), RUN_SCRIPT.into(), "sh".into()]);
            args.extend([proton.into(), exe.into()]);
            args.extend(game_args.iter().map(OsString::from));
        }
        Runner::Web { browser, page } => {
            args.extend([PROGRAM_IN_SANDBOX.into(), WEB_MARKER.into(), plan.name.into()]);
            args.extend([plan.game_dir.into(), page.file_name().unwrap_or_default().into()]);
            args.push(browser.into());
            let profile = plan.own_folder.join(web::PROFILE_DIR);
            args.extend(web::browser_args(&profile, &web::app_id(plan.game_dir)));
        }
    }
    args
}

/// The environment inside the sandbox. What the computer passes along ([`Host::env`]), the
/// session's display and runtime folder, and the home the game sees, in its own folder. Then, for
/// a Windows game, what Proton needs outside Steam: its data folder (the prefix), a Steam client
/// folder (an empty one: there is no Steam in the sandbox), the game's folder, and the Wayland
/// driver switched on where it's used; for a web game, the browser's crash reporter and Remote
/// Settings off ([`web::BROWSER_ENV`]). And the shader caches kept whole, so what was compiled once isn't thrown away and compiled again
/// mid-game (the user's own settings for them win).
fn sandbox_env(plan: &Plan, host: &Host) -> Vec<(String, OsString)> {
    let mut env = host.env.clone();
    let mut set = |key: &str, value: OsString| {
        env.retain(|(known, _)| known != key);
        env.push((key.to_string(), value));
    };
    set("HOME", plan.own_folder.join(HOME_DIR).into());
    set("PATH", "/usr/local/bin:/usr/bin:/bin".into());
    match plan.runner {
        Runner::Proton { .. } => {
            set("STEAM_COMPAT_DATA_PATH", plan.own_folder.into());
            set("STEAM_COMPAT_CLIENT_INSTALL_PATH", plan.own_folder.join(STEAM_CLIENT_DIR).into());
            set("STEAM_COMPAT_INSTALL_PATH", plan.game_dir.into());
            set("WINEPREFIX", plan.own_folder.join(PFX_DIR).into());
        }
        Runner::Web { .. } => {
            for &(key, value) in web::BROWSER_ENV {
                set(key, value.into());
            }
        }
    }
    if let Some(runtime) = &host.runtime_dir {
        set("XDG_RUNTIME_DIR", runtime.into());
    }
    match (&host.wayland, &host.x11) {
        (Some((name, _)), _) if plan.wayland => {
            set("WAYLAND_DISPLAY", name.into());
            if let Runner::Proton { .. } = plan.runner {
                set(proton::WAYLAND_SWITCH, "1".into());
            }
        }
        (_, Some((display, authority))) if !plan.wayland => {
            set("DISPLAY", display.into());
            if let Some(authority) = authority {
                set("XAUTHORITY", authority.into());
            }
        }
        _ => {}
    }
    for &(key, value) in SHADER_CACHES {
        if !env.iter().any(|(known, _)| known == key) {
            env.push((key.to_string(), value.into()));
        }
    }
    // proton-cachyos's FSR4 upgrade, off where the user hasn't set it and the run doesn't keep it:
    // at every start it downloads AMD's upscaler, which fails without the network, at length.
    if let Runner::Proton { keep_fsr4: false, .. } = plan.runner {
        if !env.iter().any(|(known, _)| known == proton::FSR4_SWITCH) {
            env.push((proton::FSR4_SWITCH.to_string(), "0".into()));
        }
    }
    env
}

/// Whether the variable `key` goes into the sandbox: the locale and timezone, the user's name, and
/// the variables that tune Proton, Wine and the graphics stack, as the user set them — but not
/// what the run sets itself (the prefix, the Wayland switch).
fn passed_along(key: &str) -> bool {
    let tuning = PASSED_PREFIXES.iter().any(|prefix| key.starts_with(prefix));
    (PASSED_ALONG.contains(&key) || tuning) && !NOT_PASSED.contains(&key)
}

/// What the sandbox runs, `$1` Proton's folder and the rest the game and its arguments: Proton's
/// `waitforexitandrun`, the verb Steam uses (it lets the prefix's previous session end, then runs
/// the game), then `wineserver -w`, so Wine's server ends on its own and saves the prefix's
/// registry, which closing the sandbox under it would lose. The game's exit status is the run's.
pub(crate) const RUN_SCRIPT: &str = r#"proton=$1; shift; "$proton/proton" waitforexitandrun "$@"; status=$?; "$proton/files/bin/wineserver" -w 2>/dev/null; exit $status"#;

/// What gives a game the network: pasta, from passt.
pub(crate) const PASTA: &str = "pasta";
/// pasta's arguments, before the command it runs ([`command`]): the game's network set up as this
/// computer's is (its addresses and routes), quietly; nothing forwarded into it, nor out of it to
/// this computer's own ports (`--tcp-ports` to `--udp-ns`, none); and no address in it standing
/// for this computer (`--map-host-loopback`, `--map-guest-addr`, none) — by default the gateway's
/// would, and what listens on this computer's loopback would be the game's to reach. Name lookups
/// sent to [`DNS_ADDRESS`] are passed on to this computer's own resolver.
const PASTA_ARGS: &[&str] = &[
    "--config-net",
    "--quiet",
    "--tcp-ports",
    "none",
    "--udp-ports",
    "none",
    "--tcp-ns",
    "none",
    "--udp-ns",
    "none",
    "--map-host-loopback",
    "none",
    "--map-guest-addr",
    "none",
    "--dns-forward",
    DNS_ADDRESS,
];
/// Where a game given the network sends its name lookups, which pasta passes on to this
/// computer's own resolver (the first its resolv.conf names) — which may be one this computer
/// serves itself, on its loopback (systemd-resolved's 127.0.0.53), out of the game's reach. A
/// link-local address, no real computer's.
const DNS_ADDRESS: &str = "169.254.1.1";
/// Where the sandbox's own resolv.conf is kept, in the user's cache folder ([`Host::resolver`]).
const RESOLV_CONF_HERE: &str = "win_ter/resolv.conf";
/// Where the running program is put in the sandbox, read-only, as its first step: to set the
/// syscall filter in place, and to serve a web game.
const PROGRAM_IN_SANDBOX: &str = "/run/win_ter";
/// What the running program is started with in the sandbox to set the syscall filter in place and
/// run the rest of its arguments ([`serve_filtered_if_asked`]): a marker no command uses.
const FILTERED_MARKER: &str = "--win-ter-filtered";
/// What it is started with to serve a web game to a browser, the filter set in place first where
/// there's one ([`serve_filtered_if_asked`]): another such marker.
const WEB_MARKER: &str = "--win-ter-web";
/// What it is started with under pasta, before bubblewrap, to keep a game given the network off
/// this computer and the local network ([`keep_off_then_run`]): another such marker.
const NET_MARKER: &str = "--win-ter-net";
/// Where distributions put `ip`, for a `PATH` that leaves them out.
const SBIN_DIRS: &[&str] = &["/usr/sbin", "/sbin", "/usr/bin", "/bin"];
/// The home the game sees, in its own folder: a Windows game's Wine, and a web game's browser,
/// keep their settings there.
pub(crate) const HOME_DIR: &str = "home";
/// The Steam client folder Proton is told of, in the game's own folder: empty, as there's no Steam
/// in the sandbox.
pub(crate) const STEAM_CLIENT_DIR: &str = "steam";
/// Where Proton's script finds python3, inside the sandbox.
pub(crate) const SYSTEM_PYTHONS: &[&str] = &["/usr/bin/python3", "/bin/python3"];
/// The system folders shown read-only (where they exist): links are kept as links.
const SYSTEM_DIRS: &[&str] = &["/usr", "/etc", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/sys"];
/// The device folders and nodes shown: GPUs, controllers, sound, and ntsync.
const DEVICES: &[&str] = &["/dev/dri", "/dev/input", "/dev/snd", "/dev/ntsync"];
/// The devices in `/dev` shown by their name's start: NVIDIA's GPU nodes, and the raw HID nodes
/// controllers are read through.
const NUMBERED_DEVICES: &[&str] = &["nvidia", "hidraw"];
/// The sound servers' sockets in the runtime folder: PipeWire's, and PulseAudio's (which PipeWire
/// serves as well).
const SOUND_SOCKETS: &[&str] = &["pipewire-0", "pulse/native"];
/// The X server's sockets.
const X11_SOCKETS: &str = "/tmp/.X11-unix";
/// The variables passed into the sandbox by name.
const PASSED_ALONG: &[&str] = &["LANG", "LANGUAGE", "TZ", "USER", "LOGNAME"];
/// The variables passed into the sandbox by their name's start: the locale's, and those that tune
/// Proton, Wine, DXVK and VKD3D, the GPU drivers and Vulkan, SDL, and MangoHud.
const PASSED_PREFIXES: &[&str] = &[
    "LC_", "PROTON_", "WINE", "DXVK_", "VKD3D_", "__GL_", "MESA_", "RADV_", "VK_", "SDL_",
    "MANGOHUD",
];
/// The variables the run sets itself, which a passed-along one mustn't override.
const NOT_PASSED: &[&str] = &["WINEPREFIX", "PROTON_ENABLE_WAYLAND", "PROTON_USE_WAYLAND"];
/// The shader caches' settings, set where the user hasn't: NVIDIA's cache isn't trimmed to its size
/// limit, and Mesa's may grow to 10 GB.
const SHADER_CACHES: &[(&str, &str)] =
    &[("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP", "1"), ("MESA_SHADER_CACHE_MAX_SIZE", "10G")];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proton::tests::scratch;

    /// A computer with every kind of thing to show, for the sandbox's arguments.
    fn host() -> Host {
        Host {
            system: vec![
                (PathBuf::from("/usr"), None),
                (PathBuf::from("/bin"), Some(PathBuf::from("usr/bin"))),
            ],
            devices: vec![PathBuf::from("/dev/dri"), PathBuf::from("/dev/ntsync")],
            runtime_dir: Some(PathBuf::from("/run/user/1000")),
            wayland: Some(("wayland-0".into(), PathBuf::from("/run/user/1000/wayland-0"))),
            x11: Some((":0".into(), Some(PathBuf::from("/run/user/1000/xauth_abc")))),
            sound: vec![PathBuf::from("/run/user/1000/pipewire-0")],
            udev: Some(PathBuf::from("/run/udev")),
            resolver: Some((
                PathBuf::from("/home/u/.cache/win_ter/resolv.conf"),
                PathBuf::from("/run/systemd/resolve/stub-resolv.conf"),
            )),
            ip: Some(PathBuf::from("/usr/bin/ip")),
            own: lan::Own {
                networks: ["192.168.1.0/24", "2001:db8:1::/64"]
                    .iter()
                    .filter_map(|net| lan::Net::parse(net))
                    .collect(),
                addresses: ["192.168.1.50/32", "172.17.0.1/32", "2001:db8:1::5/128"]
                    .iter()
                    .filter_map(|net| lan::Net::parse(net))
                    .collect(),
            },
            ids: (1000, 1001),
            env: vec![
                ("LANG".into(), "own-locale".into()),
                ("DXVK_HUD".into(), "fps".into()),
                ("MESA_SHADER_CACHE_MAX_SIZE".into(), "2G".into()),
            ],
            overlays: true,
            userns_locked: true,
            program: Some(PathBuf::from("/opt/runner/runner")),
            filter: true,
        }
    }

    /// Throwaway layers and `--disable-userns` came with bubblewrap 0.8.
    #[test]
    fn overlays_and_the_userns_lock_come_with_bubblewrap_0_8() {
        assert!(from_0_8("bubblewrap 0.13.1\n"));
        assert!(from_0_8("bubblewrap 0.8.0"));
        assert!(from_0_8("bubblewrap 1.0"));
        assert!(!from_0_8("bubblewrap 0.6.1"));
        assert!(!from_0_8("nonsense"));
    }

    /// The arguments as text, to search through.
    fn words(args: &[OsString]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect()
    }

    /// Whether `seq` appears in `args`, in order and side by side.
    fn has(args: &[String], seq: &[&str]) -> bool {
        args.windows(seq.len()).any(|window| window.iter().zip(seq).all(|(arg, want)| arg == want))
    }

    /// A Windows game's run, its .exe deeper than its folder.
    fn plan<'a>(
        network: bool,
        wayland: bool,
        allow_write: &'a [PathBuf],
        game_args: &'a [String],
    ) -> Plan<'a> {
        Plan {
            name: "runner",
            runner: Runner::Proton {
                proton: Path::new("/protons/cachy"),
                exe: Path::new("/games/G/bin/g.exe"),
                game_args,
                keep_fsr4: false,
            },
            game_dir: Path::new("/games/G"),
            own_folder: Path::new("/home/u/Games/manual_run_proton_prefixes/G-1"),
            allow_read: &[],
            allow_write,
            network,
            lan: false,
            wayland,
        }
    }

    /// The sandbox by default: no network, its own IPC, a user namespace that can make no more, the
    /// system read-only with its links as links, devices, the Wayland socket (no X11), sound,
    /// Proton read-only, the game's folders read-write, run from the .exe's folder with a clean
    /// environment by the running program, which sets the syscall filter in place first, the
    /// game's arguments last, untouched.
    #[test]
    fn the_sandbox_shows_the_system_read_only_and_lets_the_game_write_only_its_folders() {
        let game_args = ["-windowed".to_string(), "--level 2".to_string()];
        let args = words(&bwrap_args(&plan(false, true, &[], &game_args), &host()));
        for seq in [
            &["--unshare-user", "--disable-userns"][..],
            &["--ro-bind", "/opt/runner/runner", PROGRAM_IN_SANDBOX],
            &["--unshare-net"],
            &["--unshare-ipc"],
            &["--new-session"],
            &["--die-with-parent"],
            &["--ro-bind", "/usr", "/usr"],
            &["--symlink", "usr/bin", "/bin"],
            &["--tmpfs", "/tmp"],
            &["--dev-bind", "/dev/dri", "/dev/dri"],
            &["--dev-bind", "/dev/ntsync", "/dev/ntsync"],
            &["--ro-bind", "/run/udev", "/run/udev"],
            &["--perms", "0700", "--dir", "/run/user/1000"],
            &["--ro-bind", "/run/user/1000/wayland-0", "/run/user/1000/wayland-0"],
            &["--ro-bind", "/run/user/1000/pipewire-0", "/run/user/1000/pipewire-0"],
            &["--overlay-src", "/protons/cachy", "--tmp-overlay", "/protons/cachy"],
            &["--bind", "/games/G", "/games/G"],
            &[
                "--bind",
                "/home/u/Games/manual_run_proton_prefixes/G-1",
                "/home/u/Games/manual_run_proton_prefixes/G-1",
            ],
            &["--chdir", "/games/G/bin", "--clearenv"],
            &["--setenv", "WAYLAND_DISPLAY", "wayland-0"],
            &["--setenv", "PROTON_ENABLE_WAYLAND", "1"],
            &[
                "--",
                PROGRAM_IN_SANDBOX,
                FILTERED_MARKER,
                "runner",
                "/bin/sh",
                "-c",
                RUN_SCRIPT,
                "sh",
                "/protons/cachy",
                "/games/G/bin/g.exe",
                "-windowed",
                "--level 2",
            ],
        ] {
            assert!(has(&args, seq), "{seq:?} in {args:?}");
        }
        assert!(args.last().is_some_and(|last| last == "--level 2"));
        for absent in [
            X11_SOCKETS,
            "/run/user/1000/xauth_abc",
            "DISPLAY",
            "/home/u/.cache/win_ter/resolv.conf",
            "/run/systemd/resolve/stub-resolv.conf",
            "--share-net",
            "--uid",
            "--cap-drop",
        ] {
            assert!(!args.iter().any(|arg| arg == absent), "{absent} has no place here: {args:?}");
        }
        let at = |seq: &[&str]| {
            args.windows(seq.len())
                .position(|window| window.iter().zip(seq).all(|(arg, want)| arg == want))
                .unwrap()
        };
        assert!(
            at(&["--tmpfs", "/tmp"]) < at(&["--perms"]),
            "the runtime folder after the fresh /tmp"
        );
        assert!(
            at(&["--clearenv"]) < at(&["--setenv", "HOME"]),
            "the environment cleared before it's set"
        );
        assert!(
            !has(&args, &["--ro-bind", "/protons/cachy", "/protons/cachy"])
                && !has(&args, &["--bind", "/protons/cachy", "/protons/cachy"])
        );

        let older = Host { overlays: false, userns_locked: false, filter: false, ..host() };
        let args = words(&bwrap_args(&plan(false, true, &[], &game_args), &older));
        assert!(
            has(&args, &["--ro-bind", "/protons/cachy", "/protons/cachy"]),
            "read-only where there are no throwaway layers"
        );
        assert!(
            has(&args, &["--", "/bin/sh", "-c", RUN_SCRIPT]),
            "no filter to set where there's none for the architecture"
        );
        for absent in [
            "--tmp-overlay",
            "--disable-userns",
            "--unshare-user",
            PROGRAM_IN_SANDBOX,
            FILTERED_MARKER,
        ] {
            assert!(!args.iter().any(|arg| arg == absent), "{absent} has no place here: {args:?}");
        }
    }

    /// With the network (pasta's), no network namespace of bubblewrap's, and the game made the user
    /// again, with no capabilities — bubblewrap starts as root of pasta's namespace — and the
    /// sandbox's own resolv.conf shown where /etc/resolv.conf leads, after the fresh `/tmp`; on
    /// X11, the X sockets (after the fresh `/tmp`) and the authority file, the host's IPC kept, and
    /// no Wayland at all; and the folders allowed are writable.
    #[test]
    fn the_network_and_x11_add_what_they_need_and_nothing_more() {
        let allowed = [PathBuf::from("/mnt/mods")];
        let args = words(&bwrap_args(&plan(true, false, &allowed, &[]), &host()));
        let user = [
            "--unshare-user",
            "--uid",
            "1000",
            "--gid",
            "1001",
            "--cap-drop",
            "ALL",
            "--disable-userns",
        ];
        assert!(has(&args, &user), "{args:?}");
        assert!(has(
            &args,
            &[
                "--ro-bind",
                "/home/u/.cache/win_ter/resolv.conf",
                "/run/systemd/resolve/stub-resolv.conf"
            ]
        ));
        assert!(has(&args, &["--ro-bind", X11_SOCKETS, X11_SOCKETS]));
        assert!(has(&args, &["--ro-bind", "/run/user/1000/xauth_abc", "/run/user/1000/xauth_abc"]));
        assert!(has(&args, &["--setenv", "DISPLAY", ":0"]));
        assert!(has(&args, &["--bind", "/mnt/mods", "/mnt/mods"]));
        for absent in [
            "--unshare-net",
            "--unshare-ipc",
            "/run/user/1000/wayland-0",
            "WAYLAND_DISPLAY",
            "PROTON_ENABLE_WAYLAND",
        ] {
            assert!(!args.iter().any(|arg| arg == absent), "{absent} has no place here: {args:?}");
        }
        let at = |word: &str| args.iter().position(|arg| arg == word).unwrap();
        assert!(at("/tmp") < at(X11_SOCKETS));
        assert!(at("/tmp") < at("/run/systemd/resolve/stub-resolv.conf"));
        assert_eq!(args.iter().filter(|arg| *arg == "--unshare-user").count(), 1);

        let older = Host { userns_locked: false, ..host() };
        let args = words(&bwrap_args(&plan(true, true, &[], &[]), &older));
        assert!(has(&args, &user[..7]), "the user again, where no more namespaces can't be locked");
        assert!(!args.iter().any(|arg| arg == "--disable-userns"));
        let no_resolver = Host { resolver: None, ..host() };
        let args = words(&bwrap_args(&plan(true, true, &[], &[]), &no_resolver));
        assert!(!args.iter().any(|arg| arg.contains("resolv")), "{args:?}");
    }

    /// The sandbox's command is bubblewrap's; for a game given the network, under pasta — nothing
    /// forwarded in or out, no address standing for this computer, name lookups passed on.
    #[test]
    fn a_game_given_the_network_is_sandboxed_under_pasta() {
        let alone = words(&command(&plan(false, true, &[], &[]), &host()));
        assert_eq!(alone[0], "bwrap");
        assert!(!alone.iter().any(|word| word == PASTA));
        let networked = words(&command(&plan(true, true, &[], &[]), &host()));
        let bwrap = networked.iter().position(|word| word == "bwrap").unwrap();
        let dashes = networked.iter().position(|word| word == "--").unwrap();
        assert_eq!(networked[0], PASTA);
        assert_eq!(networked[1..dashes], *PASTA_ARGS);
        assert_eq!(networked[dashes + 1..dashes + 3], ["/opt/runner/runner", NET_MARKER]);
        assert_eq!(bwrap, dashes + 6, "the step under pasta, then bubblewrap: {networked:?}");
        for seq in [
            &["--config-net"][..],
            &["--tcp-ports", "none"],
            &["--udp-ports", "none"],
            &["--tcp-ns", "none"],
            &["--udp-ns", "none"],
            &["--map-host-loopback", "none"],
            &["--map-guest-addr", "none"],
            &["--dns-forward", DNS_ADDRESS],
        ] {
            assert!(has(&networked[..bwrap], seq), "{seq:?} in {networked:?}");
        }
        assert_eq!(
            networked[bwrap + 1..],
            words(&bwrap_args(&plan(true, true, &[], &[]), &host()))
        );
    }

    /// Under pasta, the running program keeps the game off what it mustn't reach before
    /// bubblewrap starts, signed with the run's name, by `ip`: the local ranges and this
    /// computer's networks and addresses outside them; let reach the local network, this
    /// computer's addresses alone. With no `ip` found, no such step (the command line refuses the
    /// run first), nor without the network.
    #[test]
    fn a_game_given_the_network_is_kept_off_this_computer_and_the_local_network_first() {
        let step = |plan: &Plan, host: &Host| {
            let command = words(&command(plan, host));
            let bwrap = command.iter().position(|word| word == "bwrap").unwrap();
            match command[..bwrap].iter().position(|word| word == "--") {
                Some(dashes) => command[dashes + 1..bwrap].to_vec(),
                None => Vec::new(),
            }
        };
        let kept_off = step(&plan(true, true, &[], &[]), &host());
        assert_eq!(kept_off[..4], ["/opt/runner/runner", NET_MARKER, "runner", "/usr/bin/ip"]);
        let nets: Vec<&str> = kept_off[4].split(',').collect();
        for net in ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "fc00::/7", "2001:db8:1::/64"]
        {
            assert!(nets.contains(&net), "{net} in {nets:?}");
        }
        for held in ["192.168.1.0/24", "192.168.1.50/32", "172.17.0.1/32", "2001:db8:1::5/128"] {
            assert!(!nets.contains(&held), "{held}, inside another, isn't listed: {nets:?}");
        }
        let lan = Plan { lan: true, ..plan(true, true, &[], &[]) };
        assert_eq!(step(&lan, &host())[4], "192.168.1.50/32,172.17.0.1/32,2001:db8:1::5/128");
        assert!(step(&plan(true, true, &[], &[]), &Host { ip: None, ..host() }).is_empty());
        assert!(step(&plan(false, true, &[], &[]), &host()).is_empty());
        assert!(DNS_ADDRESS.parse::<std::net::Ipv4Addr>().is_ok_and(|dns| dns.is_link_local()));
    }

    /// The sandbox's resolv.conf sends lookups to pasta's address; written where it's missing or
    /// different, left alone where it's as it should be, with nothing left beside it.
    #[test]
    fn the_sandboxs_resolv_conf_names_pastas_address() {
        let base = scratch("resolv");
        let file = base.join("cache/win_ter/resolv.conf");
        write_resolv_conf(&file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        let nameservers: Vec<&str> = text.lines().filter(|line| !line.starts_with('#')).collect();
        assert_eq!(nameservers, [format!("nameserver {DNS_ADDRESS}")]);
        let modified = || std::fs::metadata(&file).unwrap().modified().unwrap();
        let first = modified();
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_resolv_conf(&file).unwrap();
        assert_eq!(modified(), first, "left alone");
        std::fs::write(&file, "nameserver 127.0.0.53\n").unwrap();
        write_resolv_conf(&file).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        let beside: Vec<_> = std::fs::read_dir(file.parent().unwrap()).unwrap().collect();
        assert_eq!(beside.len(), 1, "{beside:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The environment inside: Proton's folders, the home the game sees, the user's tuning passed
    /// along (their shader-cache size winning over the default), and the sync and cache settings.
    #[test]
    fn the_sandbox_environment_carries_protons_folders_and_the_users_tuning() {
        let env = sandbox_env(&plan(false, true, &[], &[]), &host());
        let get = |key: &str| {
            env.iter()
                .find(|(known, _)| known == key)
                .map(|(_, value)| value.to_string_lossy().into_owned())
        };
        let prefix = "/home/u/Games/manual_run_proton_prefixes/G-1";
        assert_eq!(get("HOME"), Some(format!("{prefix}/home")));
        assert_eq!(get("STEAM_COMPAT_DATA_PATH").as_deref(), Some(prefix));
        assert_eq!(get("STEAM_COMPAT_CLIENT_INSTALL_PATH"), Some(format!("{prefix}/steam")));
        assert_eq!(get("STEAM_COMPAT_INSTALL_PATH").as_deref(), Some("/games/G"));
        assert_eq!(get("WINEPREFIX"), Some(format!("{prefix}/pfx")));
        assert_eq!(get("XDG_RUNTIME_DIR").as_deref(), Some("/run/user/1000"));
        assert_eq!(get("DXVK_HUD").as_deref(), Some("fps"));
        assert_eq!(get("LANG").as_deref(), Some("own-locale"));
        assert_eq!(get("MESA_SHADER_CACHE_MAX_SIZE").as_deref(), Some("2G"), "the user's own wins");
        assert_eq!(get("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP").as_deref(), Some("1"));
        assert_eq!(get("PROTON_FSR4_UPGRADE").as_deref(), Some("0"), "FSR4's download, off");
        assert_eq!(env.iter().filter(|(key, _)| key == "HOME").count(), 1);
    }

    /// proton-cachyos's FSR4 upgrade is switched off, but not where the user set it themselves,
    /// nor where the run keeps it (`--proton-fsr4-dont-unset`) — and a web game has no Proton.
    #[test]
    fn the_fsr4_upgrade_is_off_unless_the_user_or_the_run_says_otherwise() {
        let fsr4 = |plan: &Plan, host: &Host| {
            let env = sandbox_env(plan, host);
            let mut set = env.iter().filter(|(key, _)| key == proton::FSR4_SWITCH);
            let value = set.next().map(|(_, value)| value.to_string_lossy().into_owned());
            assert!(set.next().is_none(), "set once at most");
            value
        };
        assert_eq!(fsr4(&plan(false, true, &[], &[]), &host()).as_deref(), Some("0"));
        let mut theirs = host();
        theirs.env.push((proton::FSR4_SWITCH.into(), "1".into()));
        assert_eq!(fsr4(&plan(false, true, &[], &[]), &theirs).as_deref(), Some("1"));
        let mut kept = plan(false, true, &[], &[]);
        if let Runner::Proton { keep_fsr4, .. } = &mut kept.runner {
            *keep_fsr4 = true;
        }
        assert_eq!(fsr4(&kept, &host()), None);
        let page = Path::new("/games/G/index.html");
        let web = Plan {
            runner: Runner::Web { browser: Path::new("/usr/bin/firefox"), page },
            ..plan(false, true, &[], &[])
        };
        assert_eq!(fsr4(&web, &host()), None);
    }

    /// A web game's browser keeps no crash reports, and fetches none of Mozilla's lists, even given
    /// the network: Remote Settings is off either way.
    #[test]
    fn a_web_games_browser_fetches_no_lists_even_given_the_network() {
        let page = Path::new("/games/G/index.html");
        let env = |network: bool| {
            let web = Plan {
                runner: Runner::Web { browser: Path::new("/usr/bin/firefox"), page },
                ..plan(network, true, &[], &[])
            };
            let env = sandbox_env(&web, &host());
            let value = |key: &str| {
                env.iter().find(|(known, _)| known == key).map(|(_, value)| value.clone())
            };
            (value("MOZ_CRASHREPORTER_DISABLE"), value("MOZ_REMOTE_SETTINGS_DISABLED"))
        };
        assert_eq!(env(false), (Some("1".into()), Some("1".into())));
        assert_eq!(env(true), (Some("1".into()), Some("1".into())));
    }

    /// What goes in from the user's environment: locale, timezone, user name and tuning — not what
    /// the run sets itself, nor anything else of the session.
    #[test]
    fn only_locale_and_tuning_variables_are_passed_along() {
        for passed in [
            "LANG",
            "LC_ALL",
            "TZ",
            "PROTON_LOG",
            "DXVK_HUD",
            "VKD3D_CONFIG",
            "WINEDEBUG",
            "MANGOHUD",
            "MANGOHUD_CONFIG",
            "__GL_SYNC_TO_VBLANK",
            "SDL_GAMECONTROLLERCONFIG",
        ] {
            assert!(passed_along(passed), "{passed}");
        }
        for kept_out in [
            "WINEPREFIX",
            "PROTON_ENABLE_WAYLAND",
            "PROTON_USE_WAYLAND",
            "SSH_AUTH_SOCK",
            "DBUS_SESSION_BUS_ADDRESS",
            "HOME",
            "PATH",
            "GNUPGHOME",
            "DISPLAY",
        ] {
            assert!(!passed_along(kept_out), "{kept_out}");
        }
    }

    /// The run script runs Proton's verb with the game and its arguments as given, waits for Wine's
    /// server, and exits with the game's status. Run here by `sh` against a stand-in.
    #[test]
    fn the_run_script_passes_everything_and_keeps_the_games_status() {
        let base = scratch("script");
        let proton = base.join("proton-dir");
        std::fs::create_dir_all(proton.join("files/bin")).unwrap();
        let write = |path: PathBuf, body: &str| {
            std::fs::write(&path, body).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let log = base.join("log");
        write(
            proton.join("proton"),
            &format!("#!/bin/sh\nprintf '%s|' \"$@\" >> '{}'; exit 3\n", log.display()),
        );
        write(
            proton.join("files/bin/wineserver"),
            &format!("#!/bin/sh\necho \" wineserver $*\" >> '{}'\n", log.display()),
        );
        let status = Command::new("/bin/sh")
            .args(["-c", RUN_SCRIPT, "sh"])
            .arg(&proton)
            .args(["/g/game.exe", "-a b", "--c"])
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(3), "the game's status");
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "waitforexitandrun|/g/game.exe|-a b|--c| wineserver -w\n"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// `PATH` is searched for executables only, in its order.
    #[test]
    fn programs_are_found_on_path() {
        assert!(on_path("sh"));
        assert!(!on_path("no-such-program-anywhere"));
        assert!(path_hits("sh").iter().all(|hit| hit.ends_with("sh")));
    }
}
