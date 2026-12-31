use anyhow::{Context, Result};
use binaric::bundle::{load_key_file, load_pubkey_file, TrustedPubKey};
use charm::commands::{self, Clock, Cx, Push};
use charm::output::{report, Clean};
use charm::{link, pack, screen};
use clap::{Args, Parser, Subcommand};
use kernel_core::sig::OwnerKey;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Claims a Binaric kernel and sends it signed apps over USB.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Serial port. Not needed when only one board is connected.
    #[arg(long, global = true)]
    port: Option<String>,
    /// Copy the device's log to stderr.
    #[arg(long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show who owns the device and what it runs.
    Status,
    /// Make these keys the owners of an unclaimed device. Needs a press of BOOT.
    Claim {
        /// Public key file (.bpub.json). Give a second one as a backup.
        #[arg(long = "owner", required = true)]
        owners: Vec<PathBuf>,
    },
    /// Install an app, sending only the cells the device lacks.
    Push(PushArgs),
    /// Replace all owner keys of one device.
    Owners {
        /// The device, as `charm status` prints it. Compare it with a source you trust: the
        /// signed change is good for exactly this device.
        #[arg(long, value_parser = commands::parse_device)]
        device: commands::Device,
        /// Secret key file (.bkey.json) of a current owner.
        #[arg(long)]
        key: PathBuf,
        /// Public key file (.bpub.json) of a new owner.
        #[arg(long = "owner", required = true)]
        owners: Vec<PathBuf>,
        #[command(flatten)]
        seq: SeqArgs,
    },
    /// Save the picture on the board's screen as a PNG, or show it live on a web page.
    Screen {
        /// The PNG file.
        #[arg(required_unless_present = "live", conflicts_with = "live")]
        file: Option<PathBuf>,
        /// Serve a page with the live screen to this PC's browser. `charm push` works meanwhile.
        #[arg(long)]
        live: bool,
        /// TCP port for the page.
        #[arg(long, default_value_t = 8042, requires = "live")]
        at: u16,
        /// Show this text file beside the screen, and follow its changes. Lines that start with
        /// + or - are coloured like a diff.
        #[arg(long, requires = "live")]
        beside: Option<PathBuf>,
    },
    /// Explain how to remove the owners and the app, and wait for it.
    Reset,
}

#[derive(Args)]
struct SeqArgs {
    /// Sign a sequence number more than a day ahead of this PC's clock, if the device asks for one.
    /// Every later push to it then needs this too, until the clock has caught up. Anyone who gets
    /// hold of the signature can put another of your boards into the same state, so use it only if
    /// you know why the device is ahead, for example after a push from a PC with a wrong clock.
    #[arg(long)]
    allow_future_seq: bool,
}

#[derive(Args)]
struct PushArgs {
    bundle: PathBuf,
    /// Which root to install, if the bundle has several.
    #[arg(long)]
    root: Option<String>,
    /// Secret key file (.bkey.json) of an owner. Not needed on an unclaimed device.
    #[arg(long)]
    key: Option<PathBuf>,
    /// The type of board to install on and sign for.
    #[arg(long, default_value = "fnk0104", value_parser = commands::parse_board)]
    board: commands::Board,
    #[command(flatten)]
    seq: SeqArgs,
    /// Public key file (.bpub.json) of an author who must have signed the bundle.
    #[arg(long)]
    trust: Vec<PathBuf>,
    /// Let the new app go on with the state of the running one. Only for another version of the
    /// same app: a state means nothing to a different one. The old app gets it back if the new one
    /// fails.
    #[arg(long)]
    keep_state: bool,
    /// Keep a copy of the manifest.
    #[arg(long, hide = true)]
    save_manifest: Option<PathBuf>,
    /// Send a saved manifest as it is.
    #[arg(long, hide = true, conflicts_with_all = ["key", "save_manifest"])]
    raw_manifest: Option<PathBuf>,
}

struct SystemClock(Instant);
impl Clock for SystemClock {
    fn unix(&self) -> u64 {
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        since.map_or(0, |d| d.as_secs())
    }
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))
}
fn owner_keys(paths: &[PathBuf]) -> Result<Vec<OwnerKey>> {
    let load = |p: &PathBuf| {
        let file = load_pubkey_file(p)?;
        pack::owner_key(&file).with_context(|| format!("cannot use {}", p.display()))
    };
    paths.iter().map(load).collect()
}
fn trusted(path: &Path) -> Result<TrustedPubKey> {
    Ok(load_pubkey_file(path)?.to_trusted()?)
}

/// Reads and checks every file before opening the port.
fn run(cli: Cli) -> Result<()> {
    type Job = Box<dyn FnOnce(&mut Cx) -> Result<()>>;
    let job: Job = match cli.command {
        Command::Status => Box::new(commands::status),
        Command::Reset => Box::new(commands::reset),
        Command::Screen {
            file: Some(file), ..
        } => Box::new(move |cx| {
            let head = screen::save(cx.link, &file)?;
            let (w, h) = (head.width, head.height);
            writeln!(cx.out, "saved {} ({w}x{h})", file.display())?;
            Ok(())
        }),
        Command::Screen { at, beside, .. } => {
            return live(cli.port.as_deref(), cli.verbose, at, beside)
        }
        Command::Claim { owners } => {
            let keys = owner_keys(&owners)?;
            Box::new(move |cx| commands::claim(cx, &keys))
        }
        Command::Owners {
            device,
            key,
            owners,
            seq,
        } => {
            let key = load_key_file(&key)?;
            let keys = owner_keys(&owners)?;
            Box::new(move |cx| commands::owners(cx, device, &key, &keys, seq.allow_future_seq))
        }
        Command::Push(a) => {
            let trust: Vec<_> = a.trust.iter().map(|p| trusted(p)).collect::<Result<_>>()?;
            let push = Push {
                app: pack::pack(&read(&a.bundle)?, a.root.as_deref(), &trust)?,
                board: a.board,
                allow_future_seq: a.seq.allow_future_seq,
                key: a.key.as_deref().map(load_key_file).transpose()?,
                save_manifest: a.save_manifest,
                raw_manifest: a.raw_manifest.as_deref().map(read).transpose()?,
                keep_state: a.keep_state,
            };
            Box::new(move |cx| commands::push(cx, &push))
        }
    };
    let mut link = link::open(cli.port.as_deref(), cli.verbose)?;
    job(&mut Cx {
        link: &mut link,
        clock: &mut SystemClock(Instant::now()),
        out: Clean::new(&mut std::io::stdout()),
    })
}

/// Until Ctrl-C. A board that is unplugged or restarts may come back.
fn live(port: Option<&str>, verbose: bool, at: u16, beside: Option<PathBuf>) -> Result<()> {
    let mirror = Arc::new(screen::Mirror::default());
    let at = screen::serve(at, mirror.clone(), beside)?;
    println!("live: http://127.0.0.1:{at}  (Ctrl-C ends it)");
    let mut said = String::new();
    loop {
        let r = link::open(port, verbose).and_then(|mut l| screen::watch(&mut l, &mirror));
        if let Err(e) = r {
            let text = format!("{e:#}");
            if text != said {
                report(&e, std::io::stderr());
                said = text;
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn main() -> std::process::ExitCode {
    match run(Cli::parse()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            report(&e, std::io::stderr());
            std::process::ExitCode::FAILURE
        }
    }
}
