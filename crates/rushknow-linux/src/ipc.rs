use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcCommand {
    Toggle,
    Think(Option<u64>),
    Break,
    Snooze,
    Pause,
    Stop,
    Status,
    Quit,
}

impl IpcCommand {
    pub fn format(self) -> String {
        match self {
            IpcCommand::Toggle => "toggle".to_string(),
            IpcCommand::Think(None) => "think".to_string(),
            IpcCommand::Think(Some(secs)) => format!("think {secs}"),
            IpcCommand::Break => "break".to_string(),
            IpcCommand::Snooze => "snooze".to_string(),
            IpcCommand::Pause => "pause".to_string(),
            IpcCommand::Stop => "stop".to_string(),
            IpcCommand::Status => "status".to_string(),
            IpcCommand::Quit => "quit".to_string(),
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.split_whitespace();
        let cmd = parts.next()?;
        match cmd {
            "toggle" if parts.next().is_none() => Some(Self::Toggle),
            "think" => match parts.next() {
                None => Some(Self::Think(None)),
                Some(arg) if parts.next().is_none() => {
                    let secs = arg.parse::<u64>().ok()?;
                    Some(Self::Think(Some(secs)))
                }
                _ => None,
            },
            "break" if parts.next().is_none() => Some(Self::Break),
            "snooze" if parts.next().is_none() => Some(Self::Snooze),
            "pause" if parts.next().is_none() => Some(Self::Pause),
            "stop" if parts.next().is_none() => Some(Self::Stop),
            "status" if parts.next().is_none() => Some(Self::Status),
            "quit" if parts.next().is_none() => Some(Self::Quit),
            _ => None,
        }
    }
}

pub struct IpcRequest {
    pub command: IpcCommand,
    pub reply: Sender<String>,
}

pub struct IpcServer {
    socket_path: PathBuf,
    rx: Receiver<IpcRequest>,
}

impl IpcServer {
    pub fn start() -> io::Result<Self> {
        Self::start_at(socket_path())
    }

    pub fn start_at(path: PathBuf) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }

        if path.exists() {
            // If another instance is actively listening, fail cleanly.
            if UnixStream::connect(&path).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("Une instance de Rushknow écoute déjà sur {}", path.display()),
                ));
            }
            let _ = fs::remove_file(&path);
        }

        let listener = UnixListener::bind(&path)?;
        let (tx, rx) = mpsc::channel::<IpcRequest>();

        thread::Builder::new()
            .name("rushknow-ipc".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    let Ok(stream) = incoming else {
                        continue;
                    };
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    handle_client(stream, &tx);
                }
            })?;

        Ok(Self {
            socket_path: path,
            rx,
        })
    }

    pub fn try_recv(&self) -> Option<IpcRequest> {
        self.rx.try_recv().ok()
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket_path);
    }
}

fn handle_client(mut stream: UnixStream, tx: &Sender<IpcRequest>) {
    let mut reader = match stream.try_clone() {
        Ok(clone) => BufReader::new(clone),
        Err(_) => return,
    };

    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }

    let Some(command) = IpcCommand::parse(&line) else {
        let _ = writeln!(stream, "erreur: commande inconnue");
        return;
    };

    let (reply_tx, reply_rx) = mpsc::channel();
    if tx.send(IpcRequest { command, reply: reply_tx }).is_err() {
        let _ = writeln!(stream, "erreur: serveur arrêté");
        return;
    }

    match reply_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(msg) => {
            let _ = writeln!(stream, "{msg}");
            let _ = stream.flush();
        }
        Err(_) => {
            let _ = writeln!(stream, "erreur: délai dépassé");
        }
    }
}

pub fn socket_path() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        let trimmed = runtime_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("rushknow.sock");
        }
    }
    PathBuf::from("/tmp/rushknow.sock")
}

pub fn send_command(command: IpcCommand) -> io::Result<String> {
    send_command_at(&socket_path(), command)
}

pub fn send_command_at(path: &Path, command: IpcCommand) -> io::Result<String> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    writeln!(stream, "{}", command.format())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    reader.read_line(&mut response)?;
    Ok(response.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_known_commands() {
        assert_eq!(IpcCommand::parse("toggle\n"), Some(IpcCommand::Toggle));
        assert_eq!(IpcCommand::parse("think"), Some(IpcCommand::Think(None)));
        assert_eq!(
            IpcCommand::parse("think 90\n"),
            Some(IpcCommand::Think(Some(90)))
        );
        assert_eq!(IpcCommand::Think(None).format(), "think");
        assert_eq!(IpcCommand::Think(Some(90)).format(), "think 90");
        assert_eq!(IpcCommand::parse("think -5"), None);
        assert_eq!(IpcCommand::parse("think abc"), None);
        assert_eq!(IpcCommand::parse("think 10 extra"), None);
        assert_eq!(IpcCommand::parse("break"), Some(IpcCommand::Break));
        assert_eq!(IpcCommand::Break.format(), "break");
        assert_eq!(IpcCommand::parse("break extra"), None);
        assert_eq!(IpcCommand::parse("snooze"), Some(IpcCommand::Snooze));
        assert_eq!(IpcCommand::Snooze.format(), "snooze");
        assert_eq!(IpcCommand::parse("snooze extra"), None);
        assert_eq!(IpcCommand::parse("pause"), Some(IpcCommand::Pause));
        assert_eq!(IpcCommand::parse("stop "), Some(IpcCommand::Stop));
        assert_eq!(IpcCommand::parse("status"), Some(IpcCommand::Status));
        assert_eq!(IpcCommand::parse("quit"), Some(IpcCommand::Quit));
        assert_eq!(IpcCommand::Quit.format(), "quit");
        assert_eq!(IpcCommand::parse("unknown"), None);
    }

    #[test]
    fn ipc_server_drop_removes_socket_file() {
        let path = std::env::temp_dir().join(format!(
            "rushknow-ipc-drop-test-{}.sock",
            std::process::id()
        ));
        let server = IpcServer::start_at(path.clone()).expect("server should start");
        assert!(path.exists());
        drop(server);
        assert!(!path.exists());
    }

    #[test]
    fn ipc_roundtrip_socket() {
        let path = std::env::temp_dir().join(format!(
            "rushknow-ipc-test-{}.sock",
            std::process::id()
        ));
        let server = IpcServer::start_at(path.clone()).expect("server should start");

        let client = thread::spawn({
            let path = path.clone();
            move || send_command_at(&path, IpcCommand::Status)
        });

        let mut received = None;
        for _ in 0..50 {
            if let Some(req) = server.try_recv() {
                received = Some(req);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        let req = received.expect("server should receive request");
        assert_eq!(req.command, IpcCommand::Status);
        req.reply.send("prêt".to_string()).expect("reply should send");

        let resp = client
            .join()
            .expect("client thread should finish")
            .expect("client call should succeed");
        assert_eq!(resp, "prêt");
    }
}
