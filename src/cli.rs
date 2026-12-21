//! The command line, as a library: all the `win_ter` binary is, and what a program
//! embedding it reuses rather than restating the flags.
//!
//! A run's arguments are [`RunArgs`]; [`run`] does the run and returns its exit status as a plain
//! number — the game's, or 1 where the run was refused. What the program running it brings along
//! (the name its lines are signed with, a Proton of its own, a word when the game starts) is an
//! [`Embedding`]; running on its own, it is [`Embedding::standalone`].

use std::ffi::{OsStr, OsString};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use clap::{Args, Parser};

use crate::game::{self, Kind};
use crate::prefix::{self, PastPrefix};
use crate::sandbox::{self, Host, Plan, Runner};
use crate::{folders, proton, web};

/// Run a game in a sandbox that sees only its own folders: a Windows game (.exe) through Proton,
/// or a web game (.html) in a browser
///
/// What runs the game follows from what is named. A Windows game runs on the newest Proton here,
/// on Wine's own Wayland driver where that Proton has one. A web game (an HTML5 export: its
/// index.html, or its folder) runs in Firefox, in a window of its own with no toolbars (F11 makes
/// it full screen), served from inside the sandbox with the headers threaded web games need.
/// Either way the network is cut off; --network gives the game one of its own, through pasta (from
/// passt): the internet, but not the local network (--network-lan lets it reach that too), nor
/// anything that listens on this computer itself, not even on its loopback.
///
/// The sandbox (bubblewrap) shows the system read-only, and the game's folder: a Windows game may
/// write to it, a web game only reads it. Each game also gets a folder of its own, for its saves
/// and the home it sees: a Windows game its Wine prefix, under ~/Games/manual_run_proton_prefixes;
/// a web game its browser profile, under ~/Games/manual_run_web_profiles. No folder the game sees
/// may be, or hold, one of your own folders (your home, Downloads, …) or a whole filesystem — nor
/// may a folder --allow-read or --allow-write gives it. Inside, a syscall filter (Flatpak's)
/// refuses the calls a game has no use for, and the game can make no namespaces of its own. The
/// GPU, controllers and sound reach it. Where CachyOS's game-performance (or Feral's GameMode) is
/// installed, the game runs under it.
///
/// A game that ends with an error within 20 seconds on Wayland, or is stopped then with Ctrl+C (as
/// a game that hangs has to be), is offered again on X11, as --xwayland runs it: asked on the
/// terminal, [Y/n] (with no terminal to ask, it is run again).
///
/// A Windows game another launcher has run (Steam, so far) can go on from that launcher's prefix:
/// --proton-continue-prefix runs it there, --proton-copy-prefix copies it into the game's own
/// folder first. Options go before the game or after it: a Windows game's own arguments start at
/// the first word after it that isn't one — or after --, which keeps them from being read as
/// options.
#[derive(Parser, Debug)]
#[command(name = "win_ter", version)]
pub struct Cli {
    #[command(flatten)]
    pub run: RunArgs,
}

impl Cli {
    /// Run the game, on its own ([`Embedding::standalone`]); the exit status, as [`run`] gives it.
    pub fn run(self) -> u8 {
        run(self.run, &Embedding::standalone())
    }
}

/// The game, its arguments, and how to run it.
#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct RunArgs {
    /// The game: a Windows game's .exe, or a web game's page (its .html — as a rule, index.html).
    /// Or the game's folder, where that holds one .exe (crash handlers, uninstallers and the like
    /// aside), or no .exe and an index.html
    pub game: PathBuf,
    /// Arguments for a Windows game (a web game takes none)
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub game_args: Vec<String>,
    /// Run on X11 (XWayland) instead of Wayland: for a game that misbehaves on Wayland, or to take
    /// the newest Proton when it has no Wayland driver
    #[arg(long)]
    pub xwayland: bool,
    /// Let the game reach the internet, through pasta (from passt) — not the local network
    /// (--network-lan lets it), and never what listens on this computer itself. It is cut off
    /// from them all by default
    #[arg(long)]
    pub network: bool,
    /// Let the game reach the local network too (your router, your other computers), as well as
    /// the internet — still never what listens on this computer itself
    #[arg(long)]
    pub network_lan: bool,
    /// One more folder the game may read, but not change; may be given again. A web game reads it
    /// through the browser's file dialog, for a file to load
    #[arg(long, value_name = "DIR")]
    pub allow_read: Vec<PathBuf>,
    /// One more folder the game may read and write; may be given again. Windows games only: a web
    /// game writes nowhere but its own folder
    #[arg(long, value_name = "DIR")]
    pub allow_write: Vec<PathBuf>,
    /// The Proton to run the game on, instead of the newest. Either its name (as its `version` file
    /// gives it, and each run's first line says it), or any part of one, such as "cachyos" or
    /// "GE-Proton11" (the newest match is taken); or its folder, the one holding its `proton`
    /// script and `version` file, such as /usr/share/steam/compatibilitytools.d/proton-cachyos-slr.
    /// Naming the script itself works too
    #[arg(long, value_name = "NAME|FOLDER", help_heading = PROTON_OPTIONS)]
    pub proton: Option<String>,
    /// The game's own folder (its Wine prefix, where it keeps its saves, and the home it sees),
    /// instead of the one made for it under ~/Games/manual_run_proton_prefixes; a Steam game's is
    /// its folder in Steam's steamapps/compatdata
    #[arg(long, value_name = "DIR", help_heading = PROTON_OPTIONS)]
    pub proton_prefix_dir: Option<PathBuf>,
    /// Run the game on the prefix another launcher made for this .exe (Steam's, so far), where it
    /// is, as --proton-prefix-dir with its folder would. Refused where no launcher has a prefix for
    /// it; where several have, a numbered menu asks which
    #[arg(long, conflicts_with = "proton_prefix_dir", help_heading = PROTON_OPTIONS)]
    pub proton_continue_prefix: bool,
    /// Copy the prefix another launcher made for this .exe into the game's own folder under
    /// ~/Games/manual_run_proton_prefixes, then run the game there: found as
    /// --proton-continue-prefix finds it, with the same menu and the same refusals, and refused
    /// where that folder is already there
    #[arg(
        long,
        conflicts_with_all = ["proton_continue_prefix", "proton_prefix_dir"],
        help_heading = PROTON_OPTIONS
    )]
    pub proton_copy_prefix: bool,
    /// Leave proton-cachyos's FSR4 upgrade on. A run turns it off otherwise (PROTON_FSR4_UPGRADE=0,
    /// where your environment doesn't set that), as at every start it downloads AMD's FSR4 upscaler
    /// for the game, which fails without --network and prints a dozen errors
    #[arg(long, help_heading = PROTON_OPTIONS)]
    pub proton_fsr4_dont_unset: bool,
    /// Run without game-performance or GameMode, even where installed
    #[arg(long)]
    pub no_performance: bool,
    /// Print the command that would run, and run nothing
    #[arg(long)]
    pub dry_run: bool,
}

/// The heading `--help` gives the options for Windows games alone, below the rest.
const PROTON_OPTIONS: &str = "Windows games (Proton)";

impl RunArgs {
    /// The words that run it again, after a program's name — in one order, however it was typed:
    /// the game first, so that sorted, the runs of a game and of the games beside it sit together;
    /// then the options it has, in the order they are declared above; then the game's arguments,
    /// after `--` where the first starts with `-` and would be read as an option. A game whose path
    /// starts with `-` is written from `./`, for the same reason.
    pub fn words(&self) -> Vec<OsString> {
        let game = match self.game.as_os_str().as_encoded_bytes().starts_with(b"-") {
            true => Path::new(".").join(&self.game),
            false => self.game.clone(),
        };
        let switch = |on: bool, flag: &str| on.then(|| vec![OsString::from(flag)]);
        let valued = |flag: &str, value: &OsStr| vec![OsString::from(flag), value.to_os_string()];
        let each = |flag: &str, dirs: &[PathBuf]| {
            Some(dirs.iter().flat_map(|dir| valued(flag, dir.as_ref())).collect())
        };
        let options = [
            switch(self.xwayland, "--xwayland"),
            switch(self.network, "--network"),
            switch(self.network_lan, "--network-lan"),
            each("--allow-read", &self.allow_read),
            each("--allow-write", &self.allow_write),
            self.proton.as_ref().map(|proton| valued("--proton", proton.as_ref())),
            self.proton_prefix_dir.as_ref().map(|dir| valued("--proton-prefix-dir", dir.as_ref())),
            switch(self.proton_continue_prefix, "--proton-continue-prefix"),
            switch(self.proton_copy_prefix, "--proton-copy-prefix"),
            switch(self.proton_fsr4_dont_unset, "--proton-fsr4-dont-unset"),
            switch(self.no_performance, "--no-performance"),
            switch(self.dry_run, "--dry-run"),
        ];
        let mut words = vec![game.into_os_string()];
        words.extend(options.into_iter().flatten().flatten());
        if self.game_args.first().is_some_and(|arg| arg.starts_with('-')) {
            words.push("--".into());
        }
        words.extend(self.game_args.iter().map(OsString::from));
        words
    }
}

/// What a program running win_ter brings to a run.
pub struct Embedding<'a> {
    /// What the run's lines are signed with: the command's name.
    pub name: &'a str,
    /// The folder of a Proton the program keeps itself, looked for beside the system's (it needn't
    /// be there yet).
    pub own_proton: Option<&'a Path>,
    /// Whether that Proton is taken whatever newer ones there are.
    pub own_proton_first: bool,
    /// Fetches a Proton into [`own_proton`](Self::own_proton) where the computer has none at all,
    /// saying first what it does; why not, where it can't. Without one, a computer with no Proton is
    /// told what to install.
    pub fetch_proton: Option<&'a dyn Fn() -> Result<(), String>>,
    /// Folders kept off `PATH` for the performance wrapper: the program's own stand-ins for tools,
    /// which the wrapper's helpers mustn't take for the system's (`game-performance` runs the
    /// system's python scripts, needing the system's python).
    pub off_path: &'a [PathBuf],
    /// Told that the game is about to start, once a run is ready — never for a dry run, nor a
    /// refused one — with the run's arguments as it takes them, settled ([`as_run`]): to run it
    /// again from anywhere, as [`RunArgs::words`] spells it.
    pub on_start: Option<&'a dyn Fn(&RunArgs)>,
    /// Told, as a run that failed on Wayland is run again on X11 ([`run`]), the failed run as
    /// [`on_start`](Self::on_start) was told it: for a program keeping runs to repeat, to keep
    /// that game's on X11 alone.
    pub on_x11_retry: Option<&'a dyn Fn(&RunArgs)>,
}

impl Embedding<'static> {
    /// Running on its own: lines signed `win_ter`, the system's Protons alone.
    pub fn standalone() -> Self {
        Embedding {
            name: "win_ter",
            own_proton: None,
            own_proton_first: false,
            fetch_proton: None,
            off_path: &[],
            on_start: None,
            on_x11_retry: None,
        }
    }
}

/// Run the game as `args` say: the game's exit status, or 1 where the run is refused, saying why
/// on stderr.
///
/// A game that fails on Wayland — it ends with an error, or is stopped with Ctrl+C (a game that
/// hangs ends no other way), within [`WAYLAND_TRIAL`] — is offered again on X11, as `--xwayland`
/// runs it: asked on the terminal, [Y/n] (with no terminal to ask, it is run again), and, taken,
/// told to the embedding program ([`Embedding::on_x11_retry`]). The second run's status is then
/// the run's.
pub fn run(args: RunArgs, embedding: &Embedding) -> u8 {
    let name = embedding.name;
    let refused = |why: String| {
        eprintln!("{name}: {why}");
        1
    };
    let ran = match launch(&args, embedding) {
        Ok(ran) => ran,
        Err(why) => return refused(why),
    };
    let Some(failed) = failed_on_wayland(&ran) else {
        return ran.status;
    };
    let ended = match ran.stopped {
        true => "was stopped (Ctrl+C)".to_string(),
        false => format!("ended with status {}", ran.status),
    };
    // A terminal shows Ctrl+C as `^C`, where its line goes on.
    let after_ctrl_c = if ran.stopped && std::io::stderr().is_terminal() { "\n" } else { "" };
    eprintln!(
        "{after_ctrl_c}{name}: the game {ended}, {:.1} s after it started, on Wayland",
        failed.lasted.as_secs_f32()
    );
    if !terminal_choice::prompt_Yn(&format!("{name}: run it again on X11 (--xwayland)?")) {
        return ran.status;
    }
    if let Some(on_x11_retry) = embedding.on_x11_retry {
        on_x11_retry(&failed.run);
    }
    // Its copy of another launcher's prefix, where it took one, is made by now: it goes on from it.
    let again = RunArgs { xwayland: true, proton_copy_prefix: false, ..args };
    launch(&again, embedding).map_or_else(refused, |ran| ran.status)
}

/// How a run went: its exit status; whether Ctrl+C stopped it (its status is then 130, as a
/// shell has it); and, where the game ran on Wayland, how.
struct Ran {
    status: u8,
    stopped: bool,
    on_wayland: Option<OnWayland>,
}

/// How a game ran on Wayland: for how long, whether X11 is there to run it on instead, and the run
/// as [`Embedding::on_start`] was told it.
struct OnWayland {
    lasted: Duration,
    x11: bool,
    run: RunArgs,
}

/// How soon a game that can't run on Wayland ends there: it fails at its start. One that ends with
/// an error, or is stopped, within this is offered again on X11 ([`run`]); one that ends later has
/// run.
pub const WAYLAND_TRIAL: Duration = Duration::from_secs(20);

/// The game's run on Wayland, where it failed there: it ended with an error (Ctrl+C's included)
/// within [`WAYLAND_TRIAL`], and X11 is there to run it on.
fn failed_on_wayland(ran: &Ran) -> Option<&OnWayland> {
    let failed = |on: &&OnWayland| ran.status != 0 && on.lasted < WAYLAND_TRIAL && on.x11;
    ran.on_wayland.as_ref().filter(failed)
}

/// What a run settles before what runs the game matters: the game, whole; its folder; the folders
/// allowed it, whole; and the user's own folders and the mount points, which no folder the game
/// sees may be or hold.
struct Settled {
    home: PathBuf,
    game: PathBuf,
    game_dir: PathBuf,
    allow_read: Vec<PathBuf>,
    allow_write: Vec<PathBuf>,
    users: Vec<(String, PathBuf)>,
    mounts: Vec<PathBuf>,
}

/// The run: the game, what runs it, and the folders it sees, checked; then a Windows game's run
/// ([`launch_windows`]) or a web game's ([`launch_web`]).
fn launch(args: &RunArgs, embedding: &Embedding) -> Result<Ran, String> {
    let home = crate::home();
    let (game, kind) = game::find(&args.game)?;
    if kind == Kind::Web {
        refuse_for_web(args, &game)?;
    }
    let game_dir = game.parent().map(Path::to_path_buf).unwrap_or_default();
    let whole = |dirs: &[PathBuf]| {
        dirs.iter()
            .map(|dir| {
                std::fs::canonicalize(dir).map_err(|_| format!("{} is no folder", dir.display()))
            })
            .collect::<Result<Vec<PathBuf>, String>>()
    };
    let (allow_read, allow_write) = (whole(&args.allow_read)?, whole(&args.allow_write)?);
    // No folder the game sees may be, or hold, the user's own folders (the home, Downloads, …) or
    // a whole filesystem: the game could read all of it, or write to it.
    let users = folders::users_folders(&crate::canonical(&home), &|key| std::env::var_os(key));
    let mounts = folders::mount_points();
    let broad = |dir: &Path| folders::too_broad(dir, &users, &mounts);
    if let Some(why) = broad(&game_dir) {
        let (verb, remedy) = match kind {
            Kind::Windows => ("write to", "put the .exe in a folder of its own"),
            Kind::Web => ("read", "put the game's files in a folder of their own"),
        };
        return Err(format!(
            "the game could {verb} all of its folder, {}, and {why} ({remedy})",
            game_dir.display()
        ));
    }
    for (flag, verb, dirs) in
        [("--allow-read", "read", &allow_read), ("--allow-write", "write to", &allow_write)]
    {
        for dir in dirs {
            if let Some(why) = broad(dir) {
                return Err(format!(
                    "{flag} {}: the game could {verb} all of it, and {why} (allow a folder inside it instead)",
                    dir.display()
                ));
            }
        }
    }
    if !sandbox::on_path("bwrap") {
        return Err("its sandbox is bubblewrap (bwrap), which isn't installed".to_string());
    }
    if (args.network || args.network_lan) && !sandbox::on_path(sandbox::PASTA) {
        return Err(format!(
            "{} gives the game a network of its own through pasta, which isn't installed (it comes in the passt package)",
            network_flag(args)
        ));
    }
    let settled = Settled { home, game, game_dir, allow_read, allow_write, users, mounts };
    match kind {
        Kind::Windows => launch_windows(args, embedding, &settled),
        Kind::Web => launch_web(args, embedding, &settled),
    }
}

/// A web game takes none of the options for Windows games, and no arguments: why, where it's
/// given any.
fn refuse_for_web(args: &RunArgs, page: &Path) -> Result<(), String> {
    let windows_only: Vec<&str> = [
        (args.proton.is_some(), "--proton"),
        (args.proton_prefix_dir.is_some(), "--proton-prefix-dir"),
        (args.proton_continue_prefix, "--proton-continue-prefix"),
        (args.proton_copy_prefix, "--proton-copy-prefix"),
        (args.proton_fsr4_dont_unset, "--proton-fsr4-dont-unset"),
        (!args.allow_write.is_empty(), "--allow-write"),
    ]
    .into_iter()
    .filter_map(|(given, flag)| given.then_some(flag))
    .collect();
    if !windows_only.is_empty() {
        let verb = if windows_only.len() == 1 { "is" } else { "are" };
        let why = match args.allow_write.is_empty() {
            true => "",
            false => " (a web game writes nowhere but its own folder, its browser's profile)",
        };
        return Err(format!(
            "{} is a web game, which runs in a browser: {} {verb} for Windows games only{why}",
            page.display(),
            windows_only.join(", ")
        ));
    }
    if !args.game_args.is_empty() {
        return Err(format!(
            "{} is a web game, which takes no arguments (given: {})",
            page.display(),
            args.game_args.join(" ")
        ));
    }
    Ok(())
}

/// A Windows game's run: its own folder, or another launcher's prefix; the Proton it takes; then
/// the sandbox's command — printed, for a dry run, or run, asked about first where that Proton is
/// older than the one that last ran the prefix ([`ask_older`]).
fn launch_windows(args: &RunArgs, embedding: &Embedding, settled: &Settled) -> Result<Ran, String> {
    let name = embedding.name;
    let Settled { home, game: exe, game_dir, users, mounts, .. } = settled;
    if !sandbox::SYSTEM_PYTHONS.iter().any(|python| Path::new(python).is_file()) {
        return Err("Proton runs on the system's python3, which isn't installed".to_string());
    }
    // The game's own folder; or, to go on from another launcher's, that one — where it is, or
    // copied into the game's own folder, which mustn't be there yet. Settled before a Proton is
    // fetched, so that nothing comes down for a run that can't happen.
    let given = args
        .proton_prefix_dir
        .as_deref()
        .map(|dir| std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf()));
    let own_folder = given.unwrap_or_else(|| prefix::own_folder(home, game_dir));
    if let Some(why) =
        folders::too_broad(&own_folder, users, mounts).filter(|_| !args.proton_continue_prefix)
    {
        let named = match args.proton_prefix_dir {
            Some(_) => "--proton-prefix-dir",
            None => "the game's own folder,",
        };
        return Err(format!(
            "{named} {}: the game could write to all of it, and {why} (name a folder that is the game's own)",
            own_folder.display()
        ));
    }
    if args.proton_copy_prefix && std::fs::symlink_metadata(&own_folder).is_ok() {
        return Err(format!(
            "{} is already there: the game has a prefix of its own (move it away to take over another)",
            own_folder.display()
        ));
    }
    let past = match args.proton_copy_prefix || args.proton_continue_prefix {
        true => Some(past_prefix(exe, home)?),
        false => None,
    };
    let prefix = match &past {
        Some(past) if args.proton_continue_prefix => past.folder.clone(),
        _ => own_folder,
    };

    let asked = args.proton.as_deref().map(proton_named);
    let mut protons = proton::installed(home, embedding.own_proton);
    // A Proton asked for by its folder needn't be where Steam keeps them.
    let at = asked.as_deref().and_then(|asked| proton::at(Path::new(asked), embedding.own_proton));
    if let Some(at) = at {
        if !protons.iter().any(|known| crate::canonical(&known.dir) == crate::canonical(&at.dir)) {
            protons.push(at);
        }
    }
    if protons.is_empty() && asked.is_none() {
        let fetch = embedding.fetch_proton.ok_or(
            "there's no Proton on this computer (Steam installs Valve's; proton-cachyos and GE-Proton come as packages)",
        )?;
        fetch().map_err(|why| {
            format!("no Proton on this computer, and none could be fetched: {why}")
        })?;
        protons = proton::installed(home, embedding.own_proton);
    }
    let host = Host::here();
    kept_off(args, &host)?;
    let want_wayland = !args.xwayland && host.wayland.is_some();
    let choice =
        proton::choose(&protons, asked.as_deref(), want_wayland, embedding.own_proton_first)?;
    let plan = Plan {
        name,
        runner: Runner::Proton {
            proton: &choice.proton.dir,
            exe,
            game_args: &args.game_args,
            keep_fsr4: args.proton_fsr4_dont_unset,
        },
        game_dir,
        own_folder: &prefix,
        allow_read: &settled.allow_read,
        allow_write: &settled.allow_write,
        network: args.network || args.network_lan,
        lan: args.network_lan,
        wayland: choice.wayland,
    };
    let command = sandbox_command(&plan, &host, args.no_performance);
    // The prefix as the run finds it: another launcher's, where the run goes on from it or copies it.
    let found = past.as_ref().map_or(&prefix, |past| &past.folder);
    let older = prefix::older_proton(found, &choice.proton.dir);

    if args.dry_run {
        if let Some(past) = past.as_ref().filter(|_| args.proton_copy_prefix) {
            eprintln!("{name}: would copy {} into {} first", past.described(), prefix.display());
        }
        if let Some(older) = &older {
            eprintln!("{name}: {} — a run asks first", older_said(&choice.proton.name, older));
        }
        return Ok(Ran { status: print_command(&command), stopped: false, on_wayland: None });
    }
    if let Some(older) = &older {
        ask_older(name, &choice.proton.name, older)?;
    }
    prepare_network(&plan, &host)?;
    if let Some(past) = &past {
        if args.proton_copy_prefix {
            eprintln!("{name}: copying {} into {}", past.described(), prefix.display());
            prefix::copy(&past.folder, &prefix)?;
        } else {
            eprintln!("{name}: going on from {}, where it is", past.described());
        }
    }
    for dir in [prefix.join(sandbox::HOME_DIR), prefix.join(sandbox::STEAM_CLIENT_DIR)] {
        std::fs::create_dir_all(&dir)
            .map_err(|err| format!("couldn't make {}: {err}", dir.display()))?;
    }
    let what = summary(name, &choice.proton.name, choice.note.clone(), &plan, &host, args.xwayland);
    eprintln!("{name}: {what}");
    if let Some(note) = prefix::version_note(&prefix, &choice.proton.dir) {
        eprintln!("{}", in_green(&format!("{name}: {note}")));
    }
    let run = as_run(args, exe, settled, &prefix);
    if let Some(on_start) = embedding.on_start {
        on_start(&run);
    }
    finish(&command, embedding, &plan, &host, run)
}

/// What a run on a Proton older than the one that last ran the game's prefix comes to
/// ([`prefix::older_proton`]), `proton` being that Proton's name.
fn older_said(proton: &str, older: &prefix::Older) -> String {
    format!(
        "{proton} ({}) is older than the Proton that last ran this prefix ({}), so Proton will set \
         the prefix up afresh: it deletes the files it put there, the registry among them, where \
         games keep their settings",
        older.now, older.last
    )
}

/// A run on a Proton older than the one that last ran the game's prefix ([`older_said`]): asked
/// on the terminal, [y/N]; with no terminal to ask on, refused as a no would be — a pipe mustn't
/// decide that.
fn ask_older(name: &str, proton: &str, older: &prefix::Older) -> Result<(), String> {
    let said = older_said(proton, older);
    if !std::io::stdin().is_terminal() {
        return Err(format!(
            "{said}; with no terminal to ask whether to go ahead, nothing ran (--proton picks another Proton)"
        ));
    }
    eprintln!("{name}: {said}; the files the game wrote stay");
    match terminal_choice::prompt_yN(&format!("{name}: run it on {proton} all the same?")) {
        true => Ok(()),
        false => {
            Err("nothing ran, and the prefix is as it was (--proton picks another Proton)"
                .to_string())
        }
    }
}

/// The sandbox's command run, and how it went ([`Ran`]): `run` is the run as
/// [`Embedding::on_start`] was told it. On Wayland, with X11 there to run the game on instead,
/// Ctrl+C is caught for the run ([`CtrlC`]), so that this process lives on to offer it ([`run`]).
fn finish(
    command: &[OsString],
    embedding: &Embedding,
    plan: &Plan,
    host: &Host,
    run: RunArgs,
) -> Result<Ran, String> {
    let x11 = host.x11.is_some();
    let (status, stopped, lasted) = run_command(command, embedding.off_path, plan.wayland && x11)?;
    let on_wayland = plan.wayland.then_some(OnWayland { lasted, x11, run });
    Ok(Ran { status, stopped, on_wayland })
}

/// A web game's run: its own folder, which mustn't be in use by a browser already; the browser;
/// then the sandbox's command — printed, for a dry run, or run once the folder holds the browser's
/// profile with its settings.
fn launch_web(args: &RunArgs, embedding: &Embedding, settled: &Settled) -> Result<Ran, String> {
    let name = embedding.name;
    let Settled { home, game: page, game_dir, users, mounts, .. } = settled;
    let own_folder = web::own_folder(home, game_dir);
    if let Some(why) = folders::too_broad(&own_folder, users, mounts) {
        return Err(format!(
            "the game's own folder, {}: the game could write to all of it, and {why}",
            own_folder.display()
        ));
    }
    if web::in_use(&own_folder) {
        return Err(format!(
            "{} is running already: a browser has its own folder, {}, open (close that window first)",
            page.display(),
            own_folder.display()
        ));
    }
    let host = Host::here();
    if host.program.is_none() {
        return Err(
            "couldn't find this program's own file, which serves the game inside the sandbox"
                .to_string(),
        );
    }
    kept_off(args, &host)?;
    let shown: Vec<PathBuf> = host
        .system
        .iter()
        .map(|(dir, _)| crate::canonical(dir))
        .chain([game_dir.clone()])
        .chain(settled.allow_read.iter().cloned())
        .collect();
    let browser = web::browser(&shown)?;
    let plan = Plan {
        name,
        runner: Runner::Web { browser: &browser, page },
        game_dir,
        own_folder: &own_folder,
        allow_read: &settled.allow_read,
        allow_write: &[],
        network: args.network || args.network_lan,
        lan: args.network_lan,
        wayland: !args.xwayland && host.wayland.is_some(),
    };
    let command = sandbox_command(&plan, &host, args.no_performance);

    if args.dry_run {
        return Ok(Ran { status: print_command(&command), stopped: false, on_wayland: None });
    }
    prepare_network(&plan, &host)?;
    web::prepare(&own_folder)?;
    let runs = browser.file_name().unwrap_or_default().to_string_lossy();
    let what = summary(name, &runs, None, &plan, &host, args.xwayland);
    eprintln!("{name}: {what}");
    let run = as_run(args, page, settled, &own_folder);
    if let Some(on_start) = embedding.on_start {
        on_start(&run);
    }
    finish(&command, embedding, &plan, &host, run)
}

/// The flag that gave the game the network: `--network-lan`, where given, or `--network`.
fn network_flag(args: &RunArgs) -> &'static str {
    if args.network_lan { "--network-lan" } else { "--network" }
}

/// A game given the network is kept off this computer, and the local network but for
/// `--network-lan`, by this program under pasta, with `ip` ([`sandbox::command`]): a run without
/// either is refused.
fn kept_off(args: &RunArgs, host: &Host) -> Result<(), String> {
    if !(args.network || args.network_lan) {
        return Ok(());
    }
    let off =
        if args.network_lan { "this computer" } else { "the local network and this computer" };
    if host.ip.is_none() {
        return Err(format!(
            "{} keeps the game off {off} with ip, which isn't installed (it comes in the iproute2 package)",
            network_flag(args)
        ));
    }
    if host.program.is_none() {
        return Err(format!(
            "couldn't find this program's own file, which keeps the game off {off}"
        ));
    }
    Ok(())
}

/// For a game given the network, the sandbox's own resolv.conf, written where the sandbox's
/// command has it ([`sandbox::write_resolv_conf`]).
fn prepare_network(plan: &Plan, host: &Host) -> Result<(), String> {
    match &host.resolver {
        Some((own, _)) if plan.network => sandbox::write_resolv_conf(own),
        _ => Ok(()),
    }
}

/// What `--proton` names: a Proton's name or its folder — its `proton` script, where that is
/// named, standing for its folder.
fn proton_named(asked: &str) -> String {
    let path = Path::new(asked);
    match path.parent() {
        Some(folder) if path.file_name() == Some(OsStr::new("proton")) && path.is_file() => {
            match folder.as_os_str().is_empty() {
                true => ".".to_string(),
                false => folder.to_string_lossy().into_owned(),
            }
        }
        _ => asked.to_string(),
    }
}

/// The run's arguments as it takes them, settled — its game, the folders allowed it, and its own
/// folder — to run it again from anywhere: each path whole, links followed (the game the one
/// found, where its folder was given), and a Proton named by its folder or its script, that folder
/// so. What wasn't given stays so, and the rest is as given: `--proton-copy-prefix` too, though its
/// copy is there by then, so that the same run again would be refused (a program keeping runs to
/// repeat leaves it off).
fn as_run(args: &RunArgs, game: &Path, settled: &Settled, own_folder: &Path) -> RunArgs {
    let proton = args.proton.as_deref().map(|asked| {
        let asked = proton_named(asked);
        match std::fs::canonicalize(&asked) {
            Ok(folder) if folder.is_dir() => folder.to_string_lossy().into_owned(),
            _ => asked,
        }
    });
    RunArgs {
        game: game.to_path_buf(),
        allow_read: settled.allow_read.clone(),
        allow_write: settled.allow_write.clone(),
        proton_prefix_dir: args.proton_prefix_dir.as_ref().map(|_| crate::canonical(own_folder)),
        proton,
        ..args.clone()
    }
}

/// The prefix another launcher made for the game at `exe`, for `--proton-copy-prefix` and
/// `--proton-continue-prefix` alike: the one there is, or, where there are several, the one picked
/// by its number from a menu. Why not, where no launcher has one, the menu can't show, or nothing
/// is picked.
fn past_prefix(exe: &Path, home: &Path) -> Result<PastPrefix, String> {
    let found = prefix::made_elsewhere(exe, home);
    let several = match found.as_slice() {
        [] => {
            let launchers = prefix::launchers().join(", ");
            return Err(format!(
                "no launcher here has a prefix for {} (looked in: {launchers})",
                exe.display()
            ));
        }
        [one] => return Ok(one.clone()),
        several => several,
    };
    let intro = format!("More than one prefix was made for {}:", exe.display());
    let menu = terminal_choice::Menu::new("Which one?").intro(intro);
    let mut menu = several.iter().fold(menu, |menu, past| menu.pick(past.described()));
    match terminal_choice::run_menu(&mut menu) {
        Ok(terminal_choice::Chosen::Picked(at)) => Ok(several[at].clone()),
        Ok(terminal_choice::Chosen::Cancelled) => {
            Err("no prefix was picked, so nothing ran".to_string())
        }
        Err(err) => {
            let listed: Vec<String> = several.iter().map(PastPrefix::described).collect();
            Err(format!(
                "more than one prefix was made for {} — {} — and the menu to pick one can't show: {err}",
                exe.display(),
                listed.join("; ")
            ))
        }
    }
}

/// The line said as the game starts: what runs it (`runs`: its Proton, or its browser), on what
/// display, whether it has the network, and where its own folder is; then `note`, whatever the
/// pick of a Proton needs said, and what the sandbox goes without here — each such note a line of
/// its own, signed with `name`.
fn summary(
    name: &str,
    runs: &str,
    note: Option<String>,
    plan: &Plan,
    host: &Host,
    xwayland_asked: bool,
) -> String {
    let display = match (plan.wayland, &host.x11) {
        (true, _) => "Wayland",
        (false, Some(_)) => "X11",
        (false, None) => "no display",
    };
    let network = match (plan.network, plan.lan) {
        (false, _) => "off",
        (true, false) => "on (internet only)",
        (true, true) => "on (local network too)",
    };
    let mut line = format!(
        "{runs} on {display}, network {network}; the game's own folder: {}",
        plan.own_folder.display()
    );
    let no_wayland = (!xwayland_asked && host.wayland.is_none())
        .then(|| "this session has no Wayland display".to_string());
    let unfiltered = (!host.filter).then(|| {
        format!(
            "no syscall filter for {} yet: the game's calls go unchecked",
            std::env::consts::ARCH
        )
    });
    let userns = (!host.userns_locked).then(|| {
        "this bubblewrap can't stop the game making user namespaces (that takes 0.8 or later, not setuid)".to_string()
    });
    let no_lookups = (plan.network && host.resolver.is_none())
        .then(|| "this computer has no /etc/resolv.conf: the game can't look names up".to_string());
    let notes =
        note.into_iter().chain(no_wayland).chain(unfiltered).chain(userns).chain(no_lookups);
    for note in notes {
        line.push_str(&format!("\n{name}: {note}"));
    }
    line
}

/// `line` in green, where stderr is a terminal and colour isn't turned off (`NO_COLOR`): for a note
/// that what follows is no cause for worry.
fn in_green(line: &str) -> String {
    let no_colour = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
    match std::io::stderr().is_terminal() && !no_colour {
        true => format!("\x1b[32m{line}\x1b[0m"),
        false => line.to_string(),
    }
}

/// The command that runs the sandbox ([`sandbox::command`]: bubblewrap, under pasta for a game
/// given the network), under the performance wrapper where one is installed, unless
/// `no_performance`.
fn sandbox_command(plan: &Plan, host: &Host, no_performance: bool) -> Vec<OsString> {
    let mut command: Vec<OsString> = Vec::new();
    if !no_performance {
        command.extend(performance_wrapper().map(OsString::from));
    }
    command.extend(sandbox::command(plan, host));
    command
}

/// A dry run's end: `command` printed, as a shell reads it back; its status, 0.
fn print_command(command: &[OsString]) -> u8 {
    let words: Vec<String> = command.iter().map(|word| quoted(word)).collect();
    println!("{}", words.join(" "));
    0
}

/// Run `command`, `PATH` without the folders `off_path` names (for the performance wrapper), Ctrl+C
/// caught for it where `catch_ctrl_c` ([`CtrlC`]): its exit status (128 and the signal's number,
/// for one a signal ended; 130 where Ctrl+C stopped it), whether Ctrl+C did, and how long it ran.
fn run_command(
    command: &[OsString],
    off_path: &[PathBuf],
    catch_ctrl_c: bool,
) -> Result<(u8, bool, Duration), String> {
    use std::os::unix::process::ExitStatusExt;
    let started = Instant::now();
    let ctrl_c = catch_ctrl_c.then(CtrlC::catch).flatten();
    let mut child = Command::new(&command[0]);
    child.args(&command[1..]).env("PATH", path_without(off_path));
    ends_with_this_process(&mut child);
    let status = child
        .status()
        .map_err(|err| format!("couldn't start {}: {err}", command[0].to_string_lossy()))?;
    let lasted = started.elapsed();
    // Let go of Ctrl+C before anything is asked, so that it stops this process again.
    let stopped = ctrl_c.is_some_and(|ctrl_c| ctrl_c.pressed());
    let code = match (stopped, status.code(), status.signal()) {
        (true, ..) => 130,
        (false, Some(code), _) => u8::try_from(code).unwrap_or(1),
        (false, None, Some(signal)) => u8::try_from(128 + signal).unwrap_or(1),
        (false, None, None) => 1,
    };
    Ok((code, stopped, lasted))
}

/// Have `command`'s process sent SIGTERM when this one ends, even killed outright (SIGKILL, the
/// out-of-memory killer): `PR_SET_PDEATHSIG`. The sandbox's command is pasta, or the performance
/// wrapper, or bubblewrap, and with it ended, all under it ends — bubblewrap and the game too
/// (`--die-with-parent`). Otherwise a game whose starter was killed would run on unseen, under
/// pasta, the power profile held for it. Where this process ended before the command's started,
/// that one doesn't start.
fn ends_with_this_process(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: getpid takes nothing, and can't fail.
    let parent = unsafe { libc::getpid() };
    // SAFETY: the closure runs in the new process between fork and exec, where only
    // async-signal-safe calls are sound: prctl and getppid are system calls, and it allocates
    // nothing (its errors are made from numbers).
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // This process ended between the fork and the prctl: the signal will never come.
            if libc::getppid() != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

/// Ctrl+C caught for the length of a run, where the game may be offered again ([`run`]): the
/// sandbox, also in the terminal's foreground, is stopped by it as ever, while this process lives
/// on to say so and ask. Caught once: a second Ctrl+C stops this process, as it would have. Where
/// Ctrl+C was ignored (a run started in the background), it stays so, and nothing is caught.
/// Dropped, Ctrl+C is as it was.
struct CtrlC {
    before: libc::sigaction,
}

/// Whether Ctrl+C was pressed while it was caught ([`CtrlC`]).
static CTRL_C_PRESSED: AtomicBool = AtomicBool::new(false);

/// What Ctrl+C does while it's caught: note it, and nothing more.
extern "C" fn on_ctrl_c(_signal: libc::c_int) {
    CTRL_C_PRESSED.store(true, Ordering::SeqCst);
}

impl CtrlC {
    /// Catch Ctrl+C (SIGINT) from now on: None where it can't be, or was ignored.
    fn catch() -> Option<Self> {
        CTRL_C_PRESSED.store(false, Ordering::SeqCst);
        // SAFETY: sigaction with structs zeroed, then filled in (the handler only stores to an
        // atomic, which a signal handler may); `before` is put back as it was where it says
        // SIGINT was ignored, and on drop otherwise.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_ctrl_c as extern "C" fn(libc::c_int) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESETHAND | libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            let mut before: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGINT, &action, &mut before) != 0 {
                return None;
            }
            if before.sa_sigaction == libc::SIG_IGN {
                libc::sigaction(libc::SIGINT, &before, std::ptr::null_mut());
                return None;
            }
            Some(CtrlC { before })
        }
    }

    /// Whether Ctrl+C was pressed since it was caught.
    fn pressed(&self) -> bool {
        CTRL_C_PRESSED.load(Ordering::SeqCst)
    }
}

impl Drop for CtrlC {
    fn drop(&mut self) {
        // SAFETY: puts back the disposition `catch` found, which the kernel gave it.
        unsafe { libc::sigaction(libc::SIGINT, &self.before, std::ptr::null_mut()) };
    }
}

/// The program the sandbox runs under for performance, where one is installed: CachyOS's
/// `game-performance` (the performance power profile while the game runs, and no idle sleep), or
/// Feral's GameMode.
fn performance_wrapper() -> Option<&'static str> {
    PERFORMANCE_WRAPPERS.iter().copied().find(|wrapper| sandbox::on_path(wrapper))
}

/// The performance wrappers, the first one installed taken.
const PERFORMANCE_WRAPPERS: &[&str] = &["game-performance", "gamemoderun"];

/// `PATH` without the folders `off_path` names, for the performance wrapper.
fn path_without(off_path: &[PathBuf]) -> OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let kept = std::env::split_paths(&path).filter(|dir| !off_path.contains(dir));
    std::env::join_paths(kept).unwrap_or(path)
}

/// `word` as a shell reads it back: bare where it may be, else in single quotes — a quote inside it
/// written `'\''` — which bash, zsh and fish read alike, but for a backslash, which fish's quotes
/// take as an escape.
fn quoted(word: &OsStr) -> String {
    let text = word.to_string_lossy();
    let bare = !text.is_empty()
        && text.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c));
    match bare {
        true => text.into_owned(),
        false => format!("'{}'", text.replace('\'', r"'\''")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The off-path folders leave `PATH` for the performance wrapper; the rest stays, in order.
    #[test]
    fn the_wrappers_path_leaves_out_the_programs_own_folders() {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let first = std::env::split_paths(&path).next();
        let off: Vec<PathBuf> = first.iter().cloned().collect();
        let kept: Vec<PathBuf> =
            std::env::split_paths(&path).filter(|dir| !off.contains(dir)).collect();
        assert_eq!(std::env::split_paths(&path_without(&off)).collect::<Vec<_>>(), kept);
        assert_eq!(path_without(&[]), path);
    }

    /// A word is bare where every shell reads it as it is, and single-quoted otherwise, a quote in
    /// it closing, escaping and reopening.
    #[test]
    fn words_are_quoted_where_a_shell_would_read_them_otherwise() {
        assert_eq!(quoted(OsStr::new("--ro-bind")), "--ro-bind");
        assert_eq!(quoted(OsStr::new("/home/u/Games/x-1a2b")), "/home/u/Games/x-1a2b");
        assert_eq!(quoted(OsStr::new("Some Game")), "'Some Game'");
        assert_eq!(quoted(OsStr::new("it's")), r"'it'\''s'");
        assert_eq!(quoted(OsStr::new("")), "''");
        assert_eq!(quoted(OsStr::new("$HOME")), "'$HOME'");
    }

    /// `--proton` names a Proton's folder by its script too, and a name as it is.
    #[test]
    fn a_proton_named_by_its_script_is_its_folder() {
        let base = crate::proton::tests::scratch("proton_named");
        crate::proton::tests::fake_proton(&base.join("p"), "100 p", false, "#!/bin/sh\n");
        let folder = base.join("p");
        assert_eq!(proton_named(folder.join("proton").to_str().unwrap()), folder.to_str().unwrap());
        assert_eq!(proton_named(folder.to_str().unwrap()), folder.to_str().unwrap());
        assert_eq!(proton_named("cachyos"), "cachyos");
        let missing = base.join("gone/proton");
        assert_eq!(proton_named(missing.to_str().unwrap()), missing.to_str().unwrap());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// What a run settled, for [`as_run`].
    fn settled(game: &Path, allow_read: &[PathBuf], allow_write: &[PathBuf]) -> Settled {
        Settled {
            home: PathBuf::from("/home/u"),
            game: game.to_path_buf(),
            game_dir: game.parent().unwrap().to_path_buf(),
            allow_read: allow_read.to_vec(),
            allow_write: allow_write.to_vec(),
            users: Vec::new(),
            mounts: Vec::new(),
        }
    }

    /// A run, as told to the embedding program, holds the paths it settled on: the game, the
    /// folders allowed it, and its own folder where it was given (followed through a link), and a
    /// Proton's folder whole where one was named by it or by its script — a name stays a name. The
    /// rest is as given, --proton-copy-prefix too.
    #[test]
    fn a_run_is_told_with_the_paths_it_settled_on() {
        let base = crate::proton::tests::scratch("as_run");
        let (protons, prefixes) = (base.join("protons/stand-in"), base.join("prefixes/game"));
        for dir in [&protons, &prefixes] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(protons.join("proton"), "#!/bin/sh\n").unwrap();
        std::os::unix::fs::symlink(base.join("prefixes"), base.join("linked")).unwrap();
        let exe = base.join("games/x/x.exe");
        let (read, write) = ([base.join("music")], [base.join("mods")]);
        let given = RunArgs {
            game: PathBuf::from("x.exe"),
            game_args: vec!["-windowed".into()],
            xwayland: true,
            network: false,
            network_lan: false,
            allow_read: vec![PathBuf::from("music")],
            allow_write: vec![PathBuf::from("mods")],
            proton: Some(protons.join("proton").to_str().unwrap().to_string()),
            proton_prefix_dir: Some(PathBuf::from("game")),
            proton_continue_prefix: false,
            proton_copy_prefix: true,
            proton_fsr4_dont_unset: true,
            no_performance: true,
            dry_run: false,
        };
        let told = as_run(&given, &exe, &settled(&exe, &read, &write), &base.join("linked/game"));
        let expected = RunArgs {
            game: exe.clone(),
            allow_read: read.to_vec(),
            allow_write: write.to_vec(),
            proton_prefix_dir: Some(crate::canonical(&prefixes)),
            proton: Some(crate::canonical(&protons).to_str().unwrap().to_string()),
            ..given.clone()
        };
        assert_eq!(told, expected);
        assert!(told.proton_copy_prefix);

        let bare = RunArgs {
            proton: Some("cachyos".into()),
            proton_prefix_dir: None,
            proton_continue_prefix: true,
            proton_copy_prefix: false,
            ..given
        };
        let told = as_run(&bare, &exe, &settled(&exe, &read, &write), &base.join("elsewhere"));
        assert_eq!((told.proton.as_deref(), told.proton_prefix_dir), (Some("cachyos"), None));
        assert!(told.proton_continue_prefix);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A run with every option it can take at once (each of a conflicting pair aside), and
    /// arguments for the game that look like options.
    fn everything() -> RunArgs {
        RunArgs {
            game: "/games/Baldur's Gate 3/bin/bg3.exe".into(),
            game_args: vec!["--network".into(), "two words".into(), "--".into()],
            xwayland: true,
            network: true,
            network_lan: true,
            allow_read: vec!["/music".into(), "/music/b b".into()],
            allow_write: vec!["/mods/a".into(), "/mods/b b".into()],
            proton: Some("GE-Proton11-12".into()),
            proton_prefix_dir: Some("/prefixes/bg3".into()),
            proton_continue_prefix: false,
            proton_copy_prefix: false,
            proton_fsr4_dont_unset: true,
            no_performance: true,
            dry_run: true,
        }
    }

    /// A run's words take the game first, then its options in the order they are declared, every
    /// option among them.
    #[test]
    fn a_runs_words_take_the_game_first_then_the_options_as_declared() {
        use clap::CommandFactory;
        let declared: Vec<String> = Cli::command()
            .get_arguments()
            .filter_map(|arg| arg.get_long())
            .filter(|long| !["help", "version"].contains(long))
            .map(|long| format!("--{long}"))
            .collect();
        let all =
            RunArgs { proton_continue_prefix: true, proton_copy_prefix: true, ..everything() };
        let words: Vec<String> =
            all.words().iter().map(|word| word.to_string_lossy().into_owned()).collect();
        assert_eq!(words[0], "/games/Baldur's Gate 3/bin/bg3.exe");
        let options = &words[1..words.iter().position(|word| word == "--").unwrap()];
        let mut flags: Vec<&String> =
            options.iter().filter(|word| word.starts_with("--")).collect();
        flags.dedup(); // --allow-read and --allow-write, each given twice
        assert_eq!(flags, declared.iter().collect::<Vec<_>>());
        assert_eq!(words[words.len() - 4..], ["--", "--network", "two words", "--"]);
    }

    /// A run's words read back as the very run: with no option and with every one, with a game's
    /// arguments that look like options or are `--` (or the first doesn't, and a later one does),
    /// and with paths that hold spaces and quotes. A game whose path starts with `-` reads back as
    /// the same file, from `./`.
    #[test]
    fn a_runs_words_read_back_as_the_run() {
        let bare = |game: &str| Cli::try_parse_from(["win_ter", game]).unwrap().run;
        let continued = RunArgs {
            proton_prefix_dir: None,
            proton_continue_prefix: true,
            game_args: vec!["-windowed".into()],
            ..everything()
        };
        let copied = RunArgs { proton_prefix_dir: None, proton_copy_prefix: true, ..everything() };
        let later = RunArgs {
            game_args: vec!["windowed".into(), "--network".into(), "-h".into()],
            ..bare("/games/ice/Game.exe")
        };
        let web = RunArgs { allow_read: vec!["/music".into()], ..bare("/games/web/index.html") };
        for given in [bare("/games/ice/Game.exe"), everything(), continued, copied, later, web] {
            let words = given.words();
            let parsed =
                Cli::try_parse_from(std::iter::once("win_ter".into()).chain(words.clone()))
                    .unwrap_or_else(|err| panic!("{words:?}: {err}"));
            assert_eq!(parsed.run, given, "{words:?}");
        }
        assert_eq!(bare("/games/ice/Game.exe").words(), ["/games/ice/Game.exe"]);

        let dashed = Cli::try_parse_from(["win_ter", "--", "-game.exe"]).unwrap().run;
        assert_eq!(dashed.game, Path::new("-game.exe"));
        let again = Cli::try_parse_from(std::iter::once("win_ter".into()).chain(dashed.words()));
        assert_eq!(again.unwrap().run.game, Path::new("./-game.exe"));
    }

    /// A run is offered again on X11 only where it failed on Wayland: an error, early on, with X11
    /// there to run it on — not a clean end, nor an error after a while, nor where X11 isn't there,
    /// nor a run that wasn't on Wayland.
    #[test]
    fn only_an_early_failure_on_wayland_is_offered_x11() {
        let on = |secs: u64, x11: bool| {
            Some(OnWayland { lasted: Duration::from_secs(secs), x11, run: everything() })
        };
        let offered = |status: u8, on_wayland: Option<OnWayland>| {
            failed_on_wayland(&Ran { status, stopped: status == 130, on_wayland }).is_some()
        };
        assert!(offered(3, on(4, true)));
        assert!(offered(130, on(4, true)), "stopped with Ctrl+C, as a game that hangs is");
        assert!(!offered(0, on(4, true)), "a clean end");
        assert!(!offered(3, on(WAYLAND_TRIAL.as_secs(), true)), "it ran a while");
        assert!(
            !offered(130, on(WAYLAND_TRIAL.as_secs(), true)),
            "it ran a while, then was stopped"
        );
        assert!(!offered(3, on(4, false)), "no X11 to run it on");
        assert!(!offered(3, None), "it ran on X11 already, or ran nothing");
    }

    /// A prefix folder named outright goes with neither way of taking another launcher's, and
    /// those two don't go together: two folders at once.
    #[test]
    fn a_prefix_folder_is_named_one_way_at_a_time() {
        for clash in [
            &["--proton-prefix-dir", "/p", "--proton-continue-prefix"][..],
            &["--proton-prefix-dir", "/p", "--proton-copy-prefix"],
            &["--proton-continue-prefix", "--proton-copy-prefix"],
        ] {
            let args = ["win_ter", "/games/ice/Game.exe"].into_iter().chain(clash.iter().copied());
            let err = Cli::try_parse_from(args).unwrap_err();
            assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict, "{clash:?}");
        }
    }

    /// The options for Windows games alone stand under a heading of their own in `--help`, after
    /// the rest; the others under none.
    #[test]
    fn protons_options_have_a_heading_of_their_own() {
        use clap::CommandFactory;
        let command = Cli::command();
        for arg in command.get_arguments().filter(|arg| arg.get_long().is_some()) {
            let long = arg.get_long().unwrap();
            let heading = arg.get_help_heading();
            match long.starts_with("proton") {
                true => assert_eq!(heading, Some(PROTON_OPTIONS), "--{long}"),
                false => assert_eq!(heading, None, "--{long}"),
            }
        }
    }
}
