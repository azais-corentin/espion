//! The pages reachable from the tailnet, over HTTPS, for as long as the program runs:
//! `tailscale serve` in the foreground, whose setting ends with it.

use std::{
    io::{self, BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

/// The port on the tailnet: 443 may be in use for something else.
const PORT: u16 = 8443;
/// How long `tailscale serve` may take; the first time it fetches a certificate.
const START: Duration = Duration::from_secs(20);

pub struct Tailscale {
    child: Child,
    pub url: String,
}

impl Tailscale {
    /// Serves the local `port`.
    pub fn serve(port: u16) -> io::Result<Self> {
        let mut child = Command::new("tailscale")
            .args(["serve", &format!("--https={PORT}")])
            .arg(format!("http://127.0.0.1:{port}"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        // It says the address, then stays. What it says goes to either output.
        let (said, lines) = mpsc::channel();
        let outputs: [Option<Box<dyn io::Read + Send>>; 2] = [
            child.stdout.take().map(|o| Box::new(o) as _),
            child.stderr.take().map(|o| Box::new(o) as _),
        ];
        for output in outputs.into_iter().flatten() {
            let said = said.clone();
            thread::spawn(move || {
                for line in BufReader::new(output).lines().map_while(Result::ok) {
                    // Read to the end, or it would stop on a full pipe.
                    let _ = said.send(line);
                }
            });
        }
        drop(said);
        let mut this = Self {
            child,
            url: String::new(),
        };
        let mut all = String::new();
        while let Ok(line) = lines.recv_timeout(START) {
            if line.starts_with("https://") {
                this.url = line.trim().to_owned();
                return Ok(this);
            }
            all += line.trim();
            all.push(' ');
        }
        Err(io::Error::other(format!("tailscale serve: {}", all.trim())))
    }
}

impl Drop for Tailscale {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
