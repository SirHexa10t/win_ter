//! A web game's run: its own folder under [`PROFILES_DIR`], holding the home it sees and the
//! browser's profile, where the game's saves are kept ([`own_folder`], [`prepare`]); the browser it
//! runs in ([`browser`]); and the sandbox's first step for it ([`serve_and_browse`]): the game's
//! folder served on the sandbox's own loopback ([`server`]), and the browser started on it.
//!
//! Browsers keep a site's storage — IndexedDB and localStorage, where web games keep their saves —
//! by its address, the port included. So every game is served at the same address, each in a
//! profile of its own, and that address never changes, or the saves would be left behind. Two
//! games run at once don't clash: each sandbox has a loopback of its own.

use std::ffi::OsString;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::sandbox::HOME_DIR;
use crate::{prefix, sandbox, server};

/// Where each web game's own folder is made, in the home: in `~/Games`, beside the Windows games'
/// ([`prefix::PREFIXES_DIR`]).
pub(crate) const PROFILES_DIR: &str = "Games/manual_run_web_profiles";
/// The browser's profile, in a web game's own folder: its settings, and the game's saves.
pub(crate) const PROFILE_DIR: &str = "profile";
/// The port every web game is served on, inside its sandbox.
pub(crate) const PORT: u16 = 8060;
/// The environment the browser is given in the sandbox: its crash reporter off, so that nothing
/// is kept to send; and Remote Settings off (Firefox's own switch for it), so that a game given
/// the network doesn't fetch Mozilla's lists at a new profile's start, and every few hours while
/// it runs: its blocklists, certificate revocations, and the trackers its tracking protection
/// blocks (some 65 MB in the profile, on Firefox 161). Its tracking protection is left without
/// lists, as none come with the browser.
pub(crate) const BROWSER_ENV: &[(&str, &str)] =
    &[("MOZ_CRASHREPORTER_DISABLE", "1"), ("MOZ_REMOTE_SETTINGS_DISABLED", "1")];

/// A web game's own folder: in [`PROFILES_DIR`] under `home`, named for the game's folder
/// `game_dir` as a Windows game's is ([`prefix::named_for`]).
pub(crate) fn own_folder(home: &Path, game_dir: &Path) -> PathBuf {
    prefix::named_for(&home.join(PROFILES_DIR), game_dir)
}

/// The browser a web game runs in: Firefox, as `PATH` finds it — or the program [`BROWSER_VAR`]
/// names, a stand-in for tests — whole, links followed. It must be in a folder the sandbox shows
/// (`shown`: the system's folders, the game's, those allowed it), or it couldn't run there; so it
/// is the distribution's package, not a Flatpak or Snap one (which can't run inside another
/// sandbox), nor a copy in the home. Why not, where there's none such.
pub(crate) fn browser(shown: &[PathBuf]) -> Result<PathBuf, String> {
    let named = std::env::var_os(BROWSER_VAR).map(PathBuf::from);
    let found = match &named {
        Some(path) => Some(path.clone()),
        None => sandbox::path_hits(BROWSER).into_iter().next(),
    };
    let found =
        found.and_then(|path| std::fs::canonicalize(path).ok()).filter(|path| path.is_file());
    let Some(found) = found else {
        return Err(match &named {
            Some(path) => format!("{BROWSER_VAR} names {}, which is no program", path.display()),
            None => format!("web games run in Firefox, which isn't installed ({PACKAGE})"),
        });
    };
    // A Snap's command is a link to snap itself, which can't run in another sandbox.
    let snap = found.file_name().is_some_and(|name| name == "snap");
    if snap || !shown.iter().any(|dir| found.starts_with(dir)) {
        return Err(format!(
            "web games run in Firefox, and this one is {}, which can't run inside the sandbox ({PACKAGE}, not a copy in your home)",
            found.display()
        ));
    }
    Ok(found)
}

/// The browser's arguments before the game's address: the game's own profile, in a browser of its
/// own (not a window of one already running), its window's app id `app_id` ([`app_id`]).
pub(crate) fn browser_args(profile: &Path, app_id: &str) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["--profile".into(), profile.into(), "--new-instance".into()];
    // `--name` is the app id on Wayland, and `--class` the window's class on X11.
    for flag in ["--name", "--class"] {
        args.extend([flag.into(), app_id.into()]);
    }
    args
}

/// The app id of a web game's window: `win_ter.` and the name of the game's folder `game_dir`, what
/// isn't a letter, a digit, `.`, `_` or `-` written `_`. So the window stands apart from the
/// user's own browser's, and window rules can pick out one game — or every web game, by its start.
pub(crate) fn app_id(game_dir: &Path) -> String {
    let name = game_dir.file_name().unwrap_or_default().to_string_lossy();
    let name: String = name
        .chars()
        .map(|c| match c.is_ascii_alphanumeric() || "._-".contains(c) {
            true => c,
            false => '_',
        })
        .collect();
    format!("{APP_ID_START}{name}")
}

/// Whether a browser has the game's own folder open already: its profile is locked, as Firefox
/// locks the one it runs on (an `fcntl` lock on [`PROFILE_LOCK`]). Another on it would only show a
/// dialog saying so.
pub(crate) fn in_use(own_folder: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let lock_file = own_folder.join(PROFILE_DIR).join(PROFILE_LOCK);
    let Ok(file) = std::fs::File::open(lock_file) else {
        return false;
    };
    // SAFETY: an all-zero `flock` is a valid one (its fields are plain integers).
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as libc::c_short;
    lock.l_whence = libc::SEEK_SET as libc::c_short;
    // SAFETY: `fcntl` reads and fills `lock`, which outlives the call, for a descriptor that is
    // open until `file` drops.
    let asked = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut lock) };
    asked == 0 && lock.l_type != libc::F_UNLCK as libc::c_short
}

/// Make the game's own folder ready for a run: the home it sees, and the browser's profile with
/// this program's settings ([`USER_JS`]) and its window's look ([`USER_CHROME`]) — written every
/// run, so they keep up with this program.
pub(crate) fn prepare(own_folder: &Path) -> Result<(), String> {
    let profile = own_folder.join(PROFILE_DIR);
    for dir in [own_folder.join(HOME_DIR), profile.join("chrome")] {
        std::fs::create_dir_all(&dir)
            .map_err(|err| format!("couldn't make {}: {err}", dir.display()))?;
    }
    for (file, text) in
        [(profile.join("user.js"), USER_JS), (profile.join("chrome/userChrome.css"), USER_CHROME)]
    {
        std::fs::write(&file, text)
            .map_err(|err| format!("couldn't write {}: {err}", file.display()))?;
    }
    Ok(())
}

/// The sandbox's first step for a web game, once the syscall filter is in place (as
/// `PROGRAM --win-ter-web NAME ROOT PAGE BROWSER ARGS…`): the folder ROOT served on 127.0.0.1 at
/// [`PORT`], from a thread; then BROWSER run with ARGS and PAGE's address, and waited for. Its exit
/// status is the step's — and so the sandbox's, which ends with it, the server too. Lines are
/// signed with `name`. Never returns.
pub(crate) fn serve_and_browse(name: &str, mut args: impl Iterator<Item = OsString>) -> ! {
    let (Some(root), Some(page), Some(browser)) = (args.next(), args.next(), args.next()) else {
        end(name, "the sandbox was given no game to serve".to_string());
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, PORT)).unwrap_or_else(|err| {
        end(name, format!("couldn't serve the game at {}: {err}", address()));
    });
    let root = PathBuf::from(root);
    let host = address();
    std::thread::spawn(move || server::serve(listener, &root, &host));
    let url = format!("http://{}/{}", address(), server::encoded(&page));
    match Command::new(&browser).args(args).arg(url).status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(err) => end(name, format!("couldn't start {}: {err}", browser.to_string_lossy())),
    }
}

/// The address the game is served at, inside its sandbox.
fn address() -> String {
    format!("{}:{PORT}", Ipv4Addr::LOCALHOST)
}

/// End the sandbox's first step, saying why, signed with `name`.
fn end(name: &str, why: String) -> ! {
    eprintln!("{name}: {why}");
    std::process::exit(127)
}

/// The variable that names another program to run web games in, instead of Firefox: a stand-in,
/// for tests.
const BROWSER_VAR: &str = "WIN_TER_BROWSER";
/// The browser web games run in.
const BROWSER: &str = "firefox";
/// Which of its packages runs inside the sandbox, as messages say.
const PACKAGE: &str =
    "it takes the distribution's package: a Flatpak or Snap one can't run inside another sandbox";
/// How every web game's app id starts ([`app_id`]).
const APP_ID_START: &str = "win_ter.";
/// The file in a profile that Firefox locks while it runs on it.
const PROFILE_LOCK: &str = ".parentlock";

/// The browser's settings for a game's profile (Firefox's `user.js`, read at every start). No
/// first-run pages, prompts or reminders; nothing sent anywhere, nor queued to send later; and,
/// for a game given the network, nothing fetched it didn't ask for — no media plugins (Google's
/// DRM module, Cisco's H.264 codec), no updates to the browser's built-in add-ons, and no new-tab
/// page made in the background, with its sponsored tiles and stories (Remote Settings goes by
/// [`BROWSER_ENV`]); the window's look ([`USER_CHROME`]) taken from the profile, its own title bar
/// kept, and Alt left to the game, not the menus; sound free to start without a click; links the
/// game opens in new windows rather than tabs, which can't be seen; and no other program handed
/// links (magnet:, sign-ins and the like).
const USER_JS: &str = r#"// Written by win_ter at every run of this game; changes here are lost.
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.aboutwelcome.enabled", false);
user_pref("trailhead.firstrun.didSeeAboutWelcome", true);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("startup.homepage_welcome_url", "");
user_pref("startup.homepage_welcome_url.additional", "");
user_pref("startup.homepage_override_url", "");
user_pref("browser.startup.page", 0);
user_pref("browser.newtabpage.enabled", false);
user_pref("browser.sessionstore.resume_from_crash", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("datareporting.policy.dataSubmissionPolicyBypassNotification", true);
user_pref("datareporting.healthreport.uploadEnabled", false);
user_pref("datareporting.usage.uploadEnabled", false);
user_pref("toolkit.telemetry.enabled", false);
user_pref("toolkit.telemetry.unified", false);
user_pref("toolkit.telemetry.archive.enabled", false);
user_pref("toolkit.telemetry.shutdownPingSender.enabled", false);
user_pref("toolkit.telemetry.firstShutdownPing.enabled", false);
user_pref("toolkit.telemetry.newProfilePing.enabled", false);
user_pref("toolkit.telemetry.updatePing.enabled", false);
user_pref("toolkit.telemetry.bhrPing.enabled", false);
user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);
user_pref("app.shield.optoutstudies.enabled", false);
user_pref("app.normandy.enabled", false);
user_pref("browser.discovery.enabled", false);
user_pref("browser.tabs.crashReporting.sendReport", false);
user_pref("browser.crashReports.unsubmittedCheck.autoSubmit2", false);
user_pref("network.captive-portal-service.enabled", false);
user_pref("network.connectivity-service.enabled", false);
user_pref("browser.safebrowsing.malware.enabled", false);
user_pref("browser.safebrowsing.phishing.enabled", false);
user_pref("browser.safebrowsing.downloads.enabled", false);
user_pref("browser.safebrowsing.downloads.remote.enabled", false);
user_pref("extensions.pocket.enabled", false);
user_pref("extensions.update.enabled", false);
user_pref("app.update.auto", false);
user_pref("browser.search.update", false);
user_pref("browser.region.update.enabled", false);
user_pref("browser.region.network.url", "");
user_pref("dom.push.enabled", false);
user_pref("identity.fxaccounts.enabled", false);
user_pref("signon.rememberSignons", false);
user_pref("network.prefetch-next", false);
user_pref("network.dns.disablePrefetch", true);
user_pref("network.predictor.enabled", false);
user_pref("browser.translations.enable", false);
user_pref("browser.ml.enable", false);
user_pref("media.gmp-manager.updateEnabled", false);
user_pref("extensions.systemAddon.update.enabled", false);
user_pref("browser.newtab.preload", false);
user_pref("browser.newtabpage.activity-stream.feeds.topsites", false);
user_pref("browser.newtabpage.activity-stream.feeds.section.topstories", false);
user_pref("browser.newtabpage.activity-stream.showSponsored", false);
user_pref("browser.newtabpage.activity-stream.showSponsoredTopSites", false);
user_pref("browser.newtabpage.activity-stream.unifiedAds.tiles.enabled", false);
user_pref("browser.newtabpage.activity-stream.unifiedAds.spocs.enabled", false);
user_pref("permissions.default.desktop-notification", 2);
user_pref("toolkit.legacyUserProfileCustomizations.stylesheets", true);
user_pref("browser.tabs.inTitlebar", 0);
user_pref("browser.toolbars.bookmarks.visibility", "never");
user_pref("ui.key.menuAccessKeyFocuses", false);
user_pref("media.autoplay.default", 0);
user_pref("media.autoplay.blocking_policy", 0);
user_pref("full-screen-api.warning.timeout", 0);
user_pref("browser.link.open_newwindow", 2);
user_pref("browser.link.open_newwindow.restriction", 0);
user_pref("network.protocol-handler.external-default", false);
"#;

/// The look of a game's window (Firefox's `userChrome.css`): the page alone, with no tabs, address
/// bar, menus or sidebar.
const USER_CHROME: &str = r#"/* Written by win_ter at every run of this game; changes here are lost.
   The game's window shows the page alone: no tabs, address bar, menus or sidebar. F11 makes it
   full screen. */
#navigator-toolbox,
#sidebar-main,
#sidebar-box,
#sidebar-splitter {
  visibility: collapse !important;
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proton::tests::scratch;

    /// A web game's own folder is named as a Windows game's is, in a folder of its own beside
    /// theirs: so the same game gets the same one every run.
    #[test]
    fn a_web_game_gets_a_folder_of_its_own_beside_the_windows_games() {
        let home = Path::new("/home/u");
        let game = Path::new("/games/Demon Farm");
        let own = own_folder(home, game);
        assert_eq!(own.parent(), Some(Path::new("/home/u/Games/manual_run_web_profiles")));
        assert_eq!(own.file_name(), prefix::own_folder(home, game).file_name());
    }

    /// A web game's window has an app id of its own, from its folder's name, as a window rule can
    /// match it; the browser gets it both ways, Wayland's and X11's, after the game's profile.
    #[test]
    fn a_web_games_window_has_an_app_id_of_its_own() {
        assert_eq!(
            app_id(Path::new("/games/demon-farm-ludum-dare-55")),
            "win_ter.demon-farm-ludum-dare-55"
        );
        assert_eq!(
            app_id(Path::new("/games/Demon Farm (web) v1.2")),
            "win_ter.Demon_Farm__web__v1.2"
        );
        assert_eq!(app_id(Path::new("/games/jeu-été")), "win_ter.jeu-_t_");
        let args = browser_args(Path::new("/own/profile"), "win_ter.x");
        let args: Vec<&str> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "--profile",
                "/own/profile",
                "--new-instance",
                "--name",
                "win_ter.x",
                "--class",
                "win_ter.x"
            ]
        );
    }

    /// The profile holds this program's settings, rewritten every run, and the window's look; the
    /// home is made beside it. What the browser wrote is left alone.
    #[test]
    fn the_profile_is_made_with_this_programs_settings() {
        let own = scratch("prepare").join("Game-1");
        prepare(&own).unwrap();
        let profile = own.join(PROFILE_DIR);
        assert!(own.join(HOME_DIR).is_dir());
        assert_eq!(std::fs::read_to_string(profile.join("user.js")).unwrap(), USER_JS);
        assert_eq!(
            std::fs::read_to_string(profile.join("chrome/userChrome.css")).unwrap(),
            USER_CHROME
        );
        std::fs::write(profile.join("user.js"), "changed").unwrap();
        std::fs::write(profile.join("prefs.js"), "the browser's").unwrap();
        prepare(&own).unwrap();
        assert_eq!(std::fs::read_to_string(profile.join("user.js")).unwrap(), USER_JS);
        assert_eq!(std::fs::read_to_string(profile.join("prefs.js")).unwrap(), "the browser's");
        for pref in [
            "\"toolkit.telemetry.enabled\", false",
            "\"datareporting.healthreport.uploadEnabled\", false",
            "\"toolkit.legacyUserProfileCustomizations.stylesheets\", true",
            "\"network.protocol-handler.external-default\", false",
            "\"media.autoplay.default\", 0",
            "\"media.gmp-manager.updateEnabled\", false",
            "\"browser.newtab.preload\", false",
        ] {
            assert!(USER_JS.contains(&format!("user_pref({pref});")), "{pref}");
        }
        assert!(USER_JS.lines().skip(1).all(|line| line.starts_with("user_pref(")));
        let _ = std::fs::remove_dir_all(own.parent().unwrap());
    }

    /// A profile is in use while its lock is held, and not before or after; a folder with no
    /// profile yet isn't. The lock is held here as an open file's (`F_OFD_SETLK`), which the
    /// check sees as it sees a running browser's, held by another process.
    #[test]
    fn a_profile_is_in_use_while_its_lock_is_held() {
        use std::os::fd::AsRawFd;
        let own = scratch("in_use").join("Game-1");
        assert!(!in_use(&own));
        std::fs::create_dir_all(own.join(PROFILE_DIR)).unwrap();
        let lock_file = own.join(PROFILE_DIR).join(PROFILE_LOCK);
        std::fs::write(&lock_file, "").unwrap();
        assert!(!in_use(&own));
        let holder = std::fs::OpenOptions::new().write(true).open(&lock_file).unwrap();
        // SAFETY: an all-zero `flock` is a valid one; `fcntl` reads `lock`, which outlives it.
        let held = unsafe {
            let mut lock: libc::flock = std::mem::zeroed();
            lock.l_type = libc::F_WRLCK as libc::c_short;
            lock.l_whence = libc::SEEK_SET as libc::c_short;
            libc::fcntl(holder.as_raw_fd(), libc::F_OFD_SETLK, &mut lock)
        };
        assert_eq!(held, 0, "{}", std::io::Error::last_os_error());
        assert!(in_use(&own));
        drop(holder);
        assert!(!in_use(&own));
        let _ = std::fs::remove_dir_all(own.parent().unwrap());
    }
}
