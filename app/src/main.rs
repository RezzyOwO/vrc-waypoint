//! `vrcwaypoint` command line, for testing. The desktop app calls the same library functions.
#![forbid(unsafe_code)]

use std::io::{BufRead, Write};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};

use vrcwaypoint::config::Config;
use vrcwaypoint::instance::{
    Access, GroupAccess, GroupId, Instance, InstanceName, Region, UserId, WorldId,
};
use vrcwaypoint::launch::{self, BootOptions, Locations, Via};
use vrcwaypoint::steam::{self, Steam};
use vrcwaypoint::sys;
use vrcwaypoint::vrcapi::{self, LoginResult, TwoFactor};

#[derive(Parser)]
#[command(
    name = "vrcwaypoint",
    version,
    about = "Launch groups of friends into the same VRChat instance"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Build an instance location + launch link from its parts
    Build(BuildArgs),
    /// Check a location or vrchat://launch link and show its parts
    Parse { location: String },
    /// Start VRChat in an instance (refuses while VRChat is running)
    Launch {
        /// Location (wrld_…:name~…) or vrchat://launch?id=… link
        location: String,
        #[command(flatten)]
        boot: BootArgs,
        #[arg(long, value_enum, default_value_t = Via::Auto)]
        via: Via,
        /// VRChat install folder (default: found via Steam libraries)
        #[arg(long)]
        vrchat_dir: Option<PathBuf>,
        #[command(flatten)]
        steam: SteamArgs,
        /// Show what would run, start nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Steam mode: put the launch link into VRChat's Steam launch options
    ApplySteam {
        location: String,
        #[command(flatten)]
        boot: BootArgs,
        #[command(flatten)]
        steam: SteamArgs,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Put your original Steam launch options back
    Restore {
        #[command(flatten)]
        steam: SteamArgs,
        #[command(flatten)]
        write: WriteArgs,
        /// Restore even if the launch options were edited since our last write
        #[arg(long)]
        force: bool,
    },
    /// Show what was detected: Steam, accounts, VRChat, current launch options
    SteamInfo {
        #[command(flatten)]
        steam: SteamArgs,
    },
    /// VRChat account (local only; the session stays in Windows Credential Manager)
    #[command(subcommand)]
    Vrc(VrcCmd),
    /// Release tooling used by CI
    #[command(subcommand, hide = true)]
    Release(ReleaseCmd),
}

#[derive(Subcommand)]
enum ReleaseCmd {
    /// Write manifest.json + manifest.json.sig for an exe. The private key is read from the
    /// UPDATE_SIGNING_KEY environment variable (never from the command line).
    Sign {
        /// The built vrc-waypoint.exe
        exe: PathBuf,
        /// Output folder
        #[arg(long)]
        out: PathBuf,
        /// Commit the exe was built from
        #[arg(long)]
        build: String,
        /// Unix time of the build (same as WAYPOINT_BUILT_AT)
        #[arg(long)]
        built_at: u64,
        /// Release channel: "dev" (builds of develop) or "stable" (builds of main)
        #[arg(long, default_value = "dev")]
        channel: String,
        /// Everyone on an older build must update before they can use the app again
        #[arg(long)]
        force: bool,
        /// Folder with the previous release's manifest.json(.sig): its minimum build is kept
        #[arg(long)]
        previous: Option<PathBuf>,
    },
    /// Make a new signing key: writes the private half to a new file and prints the public half
    NewKey {
        /// File for the private half. Keep it offline, for example on a USB stick.
        file: PathBuf,
    },
}

#[derive(Subcommand)]
enum VrcCmd {
    /// Log in (password is never stored; 2FA supported)
    Login,
    /// Show the logged-in VRChat account
    Whoami,
    /// Log out and delete the stored session
    Logout,
    /// Invite yourself to an instance (moves a running game without a second client)
    InviteSelf { location: String },
    /// Show player count / capacity of an instance
    Instance { location: String },
}

#[derive(Args)]
struct BuildArgs {
    /// wrld_<uuid>
    #[arg(long)]
    world: WorldId,
    /// Instance name: 1-32 letters, digits or '-'
    #[arg(long)]
    name: InstanceName,
    #[arg(long, value_enum, default_value_t = AccessArg::FriendsPlus)]
    access: AccessArg,
    /// usr_<uuid> of the instance owner (all access types except public and group)
    #[arg(long)]
    owner: Option<UserId>,
    /// grp_<uuid> (access = group-*)
    #[arg(long)]
    group: Option<GroupId>,
    /// us, use, eu or jp
    #[arg(long)]
    region: Region,
}

#[derive(Clone, Copy, ValueEnum)]
enum AccessArg {
    Public,
    FriendsPlus,
    Friends,
    InvitePlus,
    Invite,
    GroupPublic,
    GroupPlus,
    GroupMembers,
}

#[derive(Args, Default)]
struct BootArgs {
    /// Desktop mode (--no-vr)
    #[arg(long)]
    desktop: bool,
    /// Frame rate cap (--fps=N)
    #[arg(long)]
    fps: Option<u16>,
    /// VRChat profile slot (--profile=N)
    #[arg(long)]
    profile: Option<u8>,
    /// --enable-debug-gui
    #[arg(long)]
    debug_gui: bool,
    /// --enable-sdk-log-levels
    #[arg(long)]
    sdk_logs: bool,
    /// --watch-worlds
    #[arg(long)]
    watch_worlds: bool,
    /// --watch-avatars
    #[arg(long)]
    watch_avatars: bool,
    /// Window size, e.g. 1920x1080
    #[arg(long, value_parser = parse_screen)]
    screen: Option<(u16, u16)>,
}

#[derive(Args)]
struct SteamArgs {
    /// Steam folder (default: from the registry)
    #[arg(long)]
    steam_dir: Option<PathBuf>,
    /// Steam account ID (userdata folder name; default: active / last used)
    #[arg(long)]
    account: Option<u32>,
}

#[derive(Args)]
struct WriteArgs {
    /// Close Steam first if it is running
    #[arg(long)]
    close_steam: bool,
    /// Show the change, write nothing
    #[arg(long)]
    dry_run: bool,
}

fn parse_screen(s: &str) -> Result<(u16, u16), String> {
    let (w, h) = s
        .split_once(['x', 'X'])
        .ok_or("use WIDTHxHEIGHT, e.g. 1920x1080")?;
    Ok((
        w.parse().map_err(|_| "bad width")?,
        h.parse().map_err(|_| "bad height")?,
    ))
}

impl From<&BootArgs> for BootOptions {
    fn from(b: &BootArgs) -> Self {
        let mut params = std::collections::BTreeMap::new();
        let mut put = |id: &str, v: String| {
            params.insert(id.to_owned(), v);
        };
        if let Some(f) = b.fps {
            put("fps", f.to_string());
        }
        if let Some(p) = b.profile {
            put("profile", p.to_string());
        }
        for (on, id) in [
            (b.debug_gui, "debug_gui"),
            (b.sdk_logs, "sdk_logs"),
            (b.watch_worlds, "watch_worlds"),
            (b.watch_avatars, "watch_avatars"),
        ] {
            if on {
                put(id, String::new());
            }
        }
        if let Some((w, h)) = b.screen {
            put("resolution", format!("{w}x{h}"));
        }
        BootOptions {
            desktop: b.desktop,
            params,
        }
    }
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Release(ReleaseCmd::NewKey { file }) => new_key(&file),
        Cmd::Release(ReleaseCmd::Sign {
            exe,
            out,
            build,
            built_at,
            channel,
            force,
            previous,
        }) => cmd_sign(
            &exe,
            &out,
            build,
            built_at,
            &channel,
            force,
            previous.as_deref(),
        ),
        Cmd::Build(a) => cmd_build(a),
        Cmd::Parse { location } => {
            let i = Instance::parse_any(&location)?;
            print_instance(&i);
            Ok(())
        }
        Cmd::Launch {
            location,
            boot,
            via,
            vrchat_dir,
            steam,
            dry_run,
        } => {
            let inst = Instance::parse_any(&location)?;
            let boot = BootOptions::from(&boot);
            let plan = launch::plan(
                &inst,
                &boot,
                via,
                &Locations {
                    vrchat_dir: vrchat_dir.as_deref(),
                    steam_dir: steam.steam_dir.as_deref(),
                },
            )?;
            println!("via:     {}", plan.via);
            println!("program: {}", plan.program.display());
            for a in &plan.args {
                println!("arg:     {a}");
            }
            if plan.via == "steam" && !boot.args().is_empty() {
                println!("note: boot options through the Steam link are untested");
            }
            if dry_run {
                if sys::is_running(sys::VRCHAT_EXE) {
                    println!("note: VRChat is running; a real launch would be refused");
                }
                if plan.via == "launch.exe" && !launch::steam_ready() {
                    println!("note: Steam is not running; a real launch would start it first");
                }
                println!("(dry run, nothing started)");
                return Ok(());
            }
            if plan.via == "launch.exe" && !launch::steam_ready() {
                println!("Starting Steam and waiting for it to log in…");
            }
            launch::run(&plan, steam.steam_dir.as_deref())?;
            println!("VRChat is starting.");
            Ok(())
        }
        Cmd::ApplySteam {
            location,
            boot,
            steam: s,
            write,
        } => {
            let inst = Instance::parse_any(&location)?;
            let ours = launch::launch_options_string(&inst, &BootOptions::from(&boot))?;
            let (st, account, mut cfg) = steam_context(&s)?;
            if write.dry_run && sys::is_running(sys::STEAM_EXE) {
                println!("note: Steam is running; a real run needs it closed (--close-steam)");
            }
            steam::ensure_steam_closed(&st, write.close_steam, write.dry_run)?;
            let r = steam::apply(
                &account,
                &mut cfg,
                steam::ApplyOptions {
                    ours: &ours,
                    dry_run: write.dry_run,
                },
            )?;
            r.print();
            if r.written {
                println!("Press Play on VRChat in Steam to launch into the instance.");
            }
            Ok(())
        }
        Cmd::Restore {
            steam: s,
            write,
            force,
        } => {
            let (st, account, mut cfg) = steam_context(&s)?;
            steam::ensure_steam_closed(&st, write.close_steam, write.dry_run)?;
            match steam::restore(&account, &mut cfg, force, write.dry_run)? {
                Some(r) => r.print(),
                None => println!(
                    "VRC Waypoint has not changed Steam account {}; nothing to restore.",
                    account.label()
                ),
            }
            Ok(())
        }
        Cmd::SteamInfo { steam: s } => cmd_steam_info(&s),
        Cmd::Vrc(v) => cmd_vrc(v),
    }
}

fn cmd_build(a: BuildArgs) -> Result<()> {
    let owner = |what: &str| -> Result<UserId> {
        match &a.owner {
            Some(o) => Ok(o.clone()),
            None => bail!("--owner usr_… is required for {what} instances"),
        }
    };
    let group = |access| -> Result<Access> {
        match &a.group {
            Some(g) => Ok(Access::Group {
                group: g.clone(),
                access,
            }),
            None => bail!("--group grp_… is required for group instances"),
        }
    };
    let access = match a.access {
        AccessArg::Public => Access::Public,
        AccessArg::FriendsPlus => Access::FriendsPlus {
            owner: owner("friends+")?,
        },
        AccessArg::Friends => Access::Friends {
            owner: owner("friends")?,
        },
        AccessArg::InvitePlus => Access::InvitePlus {
            owner: owner("invite+")?,
        },
        AccessArg::Invite => Access::Invite {
            owner: owner("invite")?,
        },
        AccessArg::GroupPublic => group(GroupAccess::Public)?,
        AccessArg::GroupPlus => group(GroupAccess::Plus)?,
        AccessArg::GroupMembers => group(GroupAccess::Members)?,
    };
    let i = Instance {
        world: a.world,
        name: a.name,
        access,
        region: a.region,
    };
    // belt and braces: what we print must parse back to the same thing
    debug_assert_eq!(
        Instance::parse_location(&i.location()).ok(),
        Some(i.clone())
    );
    print_instance(&i);
    Ok(())
}

fn print_instance(i: &Instance) {
    println!("location: {}", i.location());
    println!("link:     {}", i.launch_url());
    println!("world:    {}", i.world);
    println!("name:     {}", i.name);
    let access = match &i.access {
        Access::Public => "public".to_owned(),
        Access::FriendsPlus { owner } => format!("friends+ (owner {owner})"),
        Access::Friends { owner } => format!("friends (owner {owner})"),
        Access::InvitePlus { owner } => format!("invite+ (owner {owner})"),
        Access::Invite { owner } => format!("invite (owner {owner})"),
        Access::Group { group, access } => format!("group {group}, {}", access.code()),
    };
    println!("access:   {access}");
    println!("region:   {}", i.region);
}

fn steam_context(s: &SteamArgs) -> Result<(Steam, steam::Account, Config)> {
    let st = Steam::locate(s.steam_dir.as_deref())?;
    let mut cfg = Config::load()?;
    remember_active_account(&mut cfg);
    let accounts = st.accounts()?;
    let (account, why) = steam::pick_account(&accounts, s.account, &cfg)?;
    println!("Using Steam account {} ({why}).", account.label());
    if accounts.len() > 1 && s.account.is_none() {
        let others: Vec<_> = accounts
            .iter()
            .filter(|a| a.id != account.id)
            .map(|a| a.label())
            .collect();
        println!(
            "  other accounts: {} (choose with --account)",
            others.join(", ")
        );
    }
    Ok((st, account, cfg))
}

/// While Steam runs, `ActiveUser` names the account; remember it for when it's closed.
fn remember_active_account(cfg: &mut Config) {
    if let Some(id) = steam::registry_active_user() {
        if cfg.steam.last_active_account != Some(id) {
            cfg.steam.last_active_account = Some(id);
            if let Err(e) = cfg.save_steam_record() {
                eprintln!("warning: could not save settings: {e:#}");
            }
        }
    }
}

fn cmd_steam_info(s: &SteamArgs) -> Result<()> {
    let st = Steam::locate(s.steam_dir.as_deref())?;
    let mut cfg = Config::load()?;
    remember_active_account(&mut cfg);
    println!("Steam:          {}", st.root.display());
    println!(
        "Steam running:  {}",
        yes_no(sys::is_running(sys::STEAM_EXE))
    );
    println!(
        "VRChat running: {}",
        yes_no(sys::is_running(sys::VRCHAT_EXE))
    );
    match st.vrchat_dir() {
        Some(d) => println!("VRChat:         {}", d.display()),
        None => println!("VRChat:         not found in Steam libraries"),
    }
    for lib in st.library_folders() {
        println!("library:        {}", lib.display());
    }
    let accounts = st.accounts()?;
    let picked = steam::pick_account(&accounts, s.account, &cfg).ok();
    println!(
        "Steam active user (registry): {}",
        steam::registry_active_user().map_or("none (Steam closed?)".into(), |i| i.to_string())
    );
    for a in &accounts {
        let mark = if picked.as_ref().is_some_and(|(p, _)| p.id == a.id) {
            "*"
        } else {
            " "
        };
        let opts = std::fs::read_to_string(&a.localconfig)
            .map_err(anyhow::Error::from)
            .and_then(|t| vrcwaypoint::vdf::get_launch_options(&t, steam::VRCHAT_APP_ID));
        let opts = match opts {
            Ok(v) => steam::show(v.as_deref()),
            Err(e) => format!("(can't read: {e:#})"),
        };
        let managed = if cfg.steam.backups.contains_key(&a.id.to_string()) {
            " [changed by VRC Waypoint]"
        } else {
            ""
        };
        println!(
            "{mark} account {}: VRChat launch options {opts}{managed}",
            a.label()
        );
    }
    if let Some((_, why)) = picked {
        println!(
            "* = account used by apply-steam/restore ({why}); choose another with --account <id>"
        );
    }
    Ok(())
}

fn yes_no(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

fn prompt(label: &str) -> Result<String> {
    print!("{label}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

fn cmd_vrc(cmd: VrcCmd) -> Result<()> {
    match cmd {
        VrcCmd::Login => {
            println!("Your VRChat password goes only to api.vrchat.cloud and is not stored.");
            let username = prompt("VRChat username or e-mail: ")?;
            if username.is_empty() {
                bail!("no username given");
            }
            let mut client = vrcapi::Client::new();
            let result = {
                let password = rpassword::prompt_password("VRChat password: ")?;
                client.login(&username, &password)?
                // password dropped here
            };
            let user = match result {
                LoginResult::LoggedIn(u) => *u,
                LoginResult::Needs2fa(methods) => {
                    let method = if methods.contains(&TwoFactor::Totp) {
                        TwoFactor::Totp
                    } else if methods.contains(&TwoFactor::EmailOtp) {
                        TwoFactor::EmailOtp
                    } else if methods.contains(&TwoFactor::Otp) {
                        TwoFactor::Otp
                    } else {
                        bail!("VRChat asks for a two-factor method this program doesn't know");
                    };
                    let label = match method {
                        TwoFactor::Totp => "Code from your authenticator app: ",
                        TwoFactor::EmailOtp => "Code from the e-mail VRChat just sent: ",
                        TwoFactor::Otp => "Recovery code: ",
                    };
                    let code = prompt(label)?;
                    client.verify_2fa(method, &code)?;
                    client.current_user()?
                }
            };
            if let Some(s) = client.session() {
                vrcapi::store::save(s)?;
            }
            println!(
                "Logged in as {} ({}). Session saved in Windows Credential Manager.",
                user.display_name, user.id
            );
            Ok(())
        }
        VrcCmd::Whoami => {
            let mut c = vrcapi::Client::from_store()?;
            let u = c.current_user()?;
            println!("{} ({})", u.display_name, u.id);
            Ok(())
        }
        VrcCmd::Logout => {
            match vrcapi::Client::from_store() {
                Ok(mut c) => {
                    if let Err(e) = c.logout() {
                        eprintln!("warning: VRChat logout call failed ({e:#}); deleting the local session anyway");
                    }
                }
                Err(_) => println!("No stored session."),
            }
            vrcapi::store::delete()?;
            println!("Logged out; session removed from Credential Manager.");
            Ok(())
        }
        VrcCmd::InviteSelf { location } => {
            let inst = Instance::parse_any(&location)?;
            let mut c = vrcapi::Client::from_store()?;
            c.invite_self(&inst)?;
            println!(
                "Invite sent to yourself for {}. Check your notifications in VRChat.",
                inst.location()
            );
            Ok(())
        }
        VrcCmd::Instance { location } => {
            let inst = Instance::parse_any(&location)?;
            let mut c = vrcapi::Client::from_store()?;
            let (status, body) = c.instance_info(&inst)?;
            println!("HTTP {status}");
            // only instance-level fields, never other players' names or IDs
            const FIELDS: [&str; 16] = [
                "name",
                "type",
                "region",
                "n_users",
                "userCount",
                "capacity",
                "recommendedCapacity",
                "full",
                "hasCapacityForYou",
                "queueEnabled",
                "queueSize",
                "ownerId",
                "active",
                "canRequestInvite",
                "closedAt",
                "created_at",
            ];
            for f in FIELDS {
                if let Some(v) = body.get(f) {
                    println!("{f}: {v}");
                }
            }
            if let Some(m) = body.pointer("/error/message").and_then(|v| v.as_str()) {
                println!(
                    "message: {}",
                    m.chars()
                        .filter(|c| !c.is_control())
                        .take(200)
                        .collect::<String>()
                );
            }
            Ok(())
        }
    }
}

fn cmd_sign(
    exe: &std::path::Path,
    out: &std::path::Path,
    build: String,
    built_at: u64,
    channel: &str,
    force: bool,
    previous: Option<&std::path::Path>,
) -> Result<()> {
    use vrcwaypoint::update::{self, AssetInfo, Manifest};
    if channel != update::DEV_TAG && channel != update::STABLE_CHANNEL {
        bail!("--channel must be dev or stable");
    }
    let secret = std::env::var("UPDATE_SIGNING_KEY").unwrap_or_default();
    if secret.trim().is_empty() {
        bail!("UPDATE_SIGNING_KEY is not set (add it as a GitHub Actions secret)");
    }
    if !update::PUBLIC_KEYS.contains(&update::public_of(&secret)?.as_str()) {
        bail!("UPDATE_SIGNING_KEY does not match a public key compiled into the app");
    }
    // a forced update stays forced for people who skip the build it came with
    let kept = match previous {
        Some(dir) if dir.join(update::MANIFEST_NAME).is_file() => {
            let bytes = std::fs::read(dir.join(update::MANIFEST_NAME))?;
            let sig = std::fs::read_to_string(dir.join(update::SIG_NAME))?;
            let old = update::verify_manifest(&bytes, &sig, update::PUBLIC_KEYS)?;
            if old.channel != channel {
                bail!("the previous manifest is for another channel");
            }
            old.min_built_at
        }
        _ => 0,
    };
    let data = std::fs::read(exe)?;
    let m = Manifest {
        channel: channel.into(),
        version: env!("CARGO_PKG_VERSION").into(),
        build,
        built_at,
        min_built_at: if force { built_at } else { kept },
        exe: AssetInfo {
            name: update::EXE_NAME.into(),
            sha256: update::sha256_hex(&data),
            size: data.len() as u64,
        },
    };
    let bytes = serde_json::to_vec_pretty(&m)?;
    let sig = update::sign_manifest(&bytes, &secret)?;
    // self-check before publishing
    update::verify_manifest(&bytes, &sig, update::PUBLIC_KEYS)?;
    std::fs::create_dir_all(out)?;
    std::fs::write(out.join(update::MANIFEST_NAME), &bytes)?;
    std::fs::write(out.join(update::SIG_NAME), sig)?;
    println!(
        "signed {} ({} bytes, build {})",
        update::EXE_NAME,
        m.exe.size,
        m.build
    );
    Ok(())
}

/// The private half only ever goes to `file`; an existing file is never overwritten.
fn new_key(file: &std::path::Path) -> Result<()> {
    use vrcwaypoint::update;
    let secret = update::new_secret()?;
    std::fs::File::create_new(file)
        .and_then(|mut f| f.write_all(secret.as_bytes()))
        .with_context(|| format!("can't write {}", file.display()))?;
    println!("Private key: {} (never share it)", file.display());
    println!("Public key:  {}", update::public_of(&secret)?);
    Ok(())
}
