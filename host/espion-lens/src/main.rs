//! The command line: the pages, a browser on this computer's screen, the measurement.

use std::{
    io,
    net::SocketAddr,
    path::PathBuf,
    process::{Child, Command, ExitCode, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use clap::Parser;
use espion_lens::{
    result,
    run::{self, Config},
    tailscale::Tailscale,
    web::Web,
};
use espion_server::link::addr;

/// Measures a camera's lens: hold it in front of the screen, move it slowly, and follow the hints
/// on the phone.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// The cameras' addresses. Default: every camera found on the network; the one held in front
    /// of the screen is measured.
    #[arg(long, value_delimiter = ',')]
    cameras: Vec<String>,
    /// Where the results are saved [default: espion/lens in the user's data directory]
    #[arg(long, value_name = "FOLDER")]
    out: Option<PathBuf>,
    /// Where the pages are served.
    #[arg(long, default_value = "127.0.0.1:8767", value_name = "ADDRESS")]
    listen: SocketAddr,
    /// Don't open the board on this computer's screen: open the page `/screen` on another one.
    #[arg(long)]
    no_browser: bool,
    /// Don't make the phone's page reachable with Tailscale: the progress is shown on the screen.
    #[arg(long)]
    no_tailscale: bool,
}

fn main() -> ExitCode {
    match measure(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("espion-lens: {e}");
            ExitCode::FAILURE
        }
    }
}

fn measure(args: Args) -> io::Result<()> {
    let cameras = args
        .cameras
        .iter()
        .map(|a| addr::parse(a))
        .collect::<io::Result<_>>()?;
    let stop = Arc::new(AtomicBool::new(false));
    on_signal(stop.clone())?;
    let web = Web::start(args.listen)?;
    let local = format!("http://{}", web.addr());
    // Each of these ends with this function, however it ends.
    let tailscale = if args.no_tailscale {
        None
    } else {
        match Tailscale::serve(web.addr().port()) {
            Ok(t) => {
                println!("phone:  {}", t.url);
                web.set_url(t.url.clone());
                Some(t)
            }
            Err(e) => {
                eprintln!("no page for the phone: {e}");
                None
            }
        }
    };
    println!("screen: {local}/screen");
    let _browser = if args.no_browser {
        None
    } else {
        Some(Browser::open(&format!("{local}/screen"))?)
    };
    let written = run::run(
        &Config {
            cameras,
            out: args.out.unwrap_or_else(result::folder),
        },
        &web,
        &stop,
    )?;
    drop(tailscale);
    if written.is_empty() {
        println!("nothing measured");
    }
    Ok(())
}

/// Sets `stop` at Ctrl-C, at a request to end and when the terminal closes; the second time the
/// program ends at once.
fn on_signal(stop: Arc<AtomicBool>) -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (mut int, mut term, mut hup) = {
        let _in = runtime.enter();
        (
            signal(SignalKind::interrupt())?,
            signal(SignalKind::terminate())?,
            signal(SignalKind::hangup())?,
        )
    };
    std::thread::spawn(move || {
        runtime.block_on(async {
            loop {
                tokio::select! {
                    _ = int.recv() => {}
                    _ = term.recv() => {}
                    _ = hup.recv() => {}
                }
                if stop.swap(true, Ordering::Relaxed) {
                    std::process::exit(130);
                }
            }
        });
    });
    Ok(())
}

/// Firefox on the whole screen, apart from the user's own (a profile of its own); closed when
/// dropped.
struct Browser {
    child: Child,
    profile: PathBuf,
}

/// No questions, no greeting.
const PREFS: &str = r#"
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("full-screen-api.warning.timeout", 0);
user_pref("termsofuse.bypassNotification", true);
"#;

impl Browser {
    fn open(url: &str) -> io::Result<Self> {
        let profile = std::env::temp_dir().join(format!("espion-lens-{}", std::process::id()));
        std::fs::create_dir_all(&profile)?;
        std::fs::write(profile.join("user.js"), PREFS)?;
        let child = Command::new("firefox")
            .args(["--no-remote", "--profile"])
            .arg(&profile)
            .args(["--kiosk", url])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                let _ = std::fs::remove_dir_all(&profile);
                io::Error::new(
                    e.kind(),
                    format!("Firefox did not start ({e}); with --no-browser open {url} yourself"),
                )
            })?;
        Ok(Self { child, profile })
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Its helpers may still be writing for a moment.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.profile).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}
