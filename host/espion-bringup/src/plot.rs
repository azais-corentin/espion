//! A live plot of the boost session in a browser: a tiny HTTP server on the host (std only).
//!
//! - `GET /`: the page (`plot.html`), a canvas chart of LED_K and the input current.
//! - `GET /events`: server-sent events, one JSON object per board reply ([`Point`]).
//! - `POST /cmd`: a session command in the body (`duty 0.5`, `start`, `off`), handled like a
//!   line on stdin, so the session's current guard applies to it.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread,
};

const PAGE: &str = include_str!("plot.html");

/// One sample for the plot.
#[derive(Clone, Debug)]
pub struct Point {
    /// Seconds since the session started.
    pub t: f64,
    pub state: String,
    pub duty: f64,
    pub target: f64,
    /// `LED_K` through the sense divider, mV.
    pub ledk_mv: u32,
    /// The sense pin, mV.
    pub pin_mv: u32,
    /// Mean input current since the previous point, mA (`None` without a meter).
    pub in_ma: Option<f64>,
    pub phase: String,
    /// Why the session aborted, if it has.
    pub aborted: Option<String>,
}

impl Point {
    fn json(&self) -> String {
        let opt_num = |v: Option<f64>| v.map_or("null".into(), |v| format!("{v:.2}"));
        let opt_str = |v: &Option<String>| {
            v.as_ref().map_or("null".into(), |s| {
                format!("\"{}\"", s.replace(['"', '\\'], "'"))
            })
        };
        format!(
            "{{\"t\":{:.3},\"state\":\"{}\",\"duty\":{:.4},\"target\":{:.4},\"ledk\":{},\"pin\":{},\"in\":{},\"phase\":\"{}\",\"aborted\":{}}}",
            self.t,
            self.state,
            self.duty,
            self.target,
            self.ledk_mv,
            self.pin_mv,
            opt_num(self.in_ma),
            self.phase,
            opt_str(&self.aborted)
        )
    }
}

/// The running server: [`Plot::push`] sends a point to every open page.
pub struct Plot {
    pub addr: SocketAddr,
    clients: Arc<Mutex<Vec<Sender<String>>>>,
}

impl Plot {
    /// Listens on `addr`; commands posted from the page go to `commands`.
    pub fn serve(addr: SocketAddr, commands: Sender<String>) -> io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        let addr = listener.local_addr()?;
        let clients: Arc<Mutex<Vec<Sender<String>>>> = Arc::default();
        let list = clients.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let list = list.clone();
                let commands = commands.clone();
                thread::spawn(move || {
                    let _ = handle(stream, &list, &commands);
                });
            }
        });
        Ok(Self { addr, clients })
    }

    pub fn push(&self, p: &Point) {
        let line = p.json();
        let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        clients.retain(|c| c.send(line.clone()).is_ok());
    }
}

fn handle(
    mut stream: TcpStream,
    clients: &Mutex<Vec<Sender<String>>>,
    commands: &Sender<String>,
) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" {
            break;
        }
        if let Some((k, v)) = header.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut words = request.split_ascii_whitespace();
    match (words.next(), words.next()) {
        (Some("GET"), Some("/")) => {
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                PAGE.len()
            )
        }
        (Some("GET"), Some("/events")) => {
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n"
            )?;
            let (tx, rx): (Sender<String>, Receiver<String>) = mpsc::channel();
            clients.lock().unwrap_or_else(|e| e.into_inner()).push(tx);
            for line in rx {
                write!(stream, "data: {line}\n\n")?;
            }
            Ok(())
        }
        (Some("POST"), Some("/cmd")) => {
            let mut body = vec![0; length.min(64)];
            reader.read_exact(&mut body)?;
            let cmd = String::from_utf8_lossy(&body).trim().to_owned();
            let ok = matches!(
                cmd.split_ascii_whitespace().next(),
                Some("duty" | "start" | "off")
            );
            if ok {
                let _ = commands.send(cmd);
            }
            let status = if ok {
                "204 No Content"
            } else {
                "400 Bad Request"
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
        }
        _ => write!(
            stream,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_is_valid_json_even_with_quotes_in_the_abort_reason() {
        let p = Point {
            t: 1.5,
            state: "on".into(),
            duty: 0.5,
            target: 0.5,
            ledk_mv: 3663,
            pin_mv: 333,
            in_ma: None,
            phase: "Hold".into(),
            aborted: Some("input \"high\"".into()),
        };
        let v: serde_json::Value = serde_json::from_str(&p.json()).unwrap();
        assert_eq!(v["ledk"], 3663);
        assert!(v["in"].is_null());
        assert_eq!(v["aborted"], "input 'high'");
    }
}
