//! Persistent rigctld process + TCP client (Hamlib protocol).

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

pub struct Rig {
    child: Option<Child>,
    stream: Option<TcpStream>,
}

impl Rig {
    pub fn start(cfg: &ft8_core::Config) -> Result<Self, String> {
        let child = Command::new("rigctld")
            .args([
                "-m", &cfg.rig_model.to_string(),
                "-r", &cfg.rig_port,
                "-s", &cfg.rig_baud.to_string(),
                "-t", &cfg.rigctld_port.to_string(),
                "-T", "127.0.0.1",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut rig = Self { child: Some(child), stream: None };
        for _ in 0..50 {
            match TcpStream::connect(("127.0.0.1", cfg.rigctld_port)) {
                Ok(s) => {
                    s.set_read_timeout(Some(Duration::from_secs(5))).ok();
                    // Set PKTUSB once, fire-and-forget: rigctld never
                    // replies to "M PKTUSB", and reading for a reply
                    // desyncs later commands. The radio keeps the mode
                    // across frequency changes.
                    if let Ok(mut w) = s.try_clone() {
                        let _ = w.write_all(b"M PKTUSB\n");
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    rig.stream = Some(s);
                    return Ok(rig);
                }
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        }
        Err("connection refused after 10s".into())
    }

    fn cmd(&mut self, args: &str) -> Result<String, String> {
        self.cmd_timeout(args, Duration::from_secs(5))
    }

    fn cmd_timeout(&mut self, args: &str, timeout: Duration) -> Result<String, String> {
        let stream = self.stream.as_mut().ok_or("not connected")?;
        stream.set_read_timeout(Some(timeout)).ok();
        stream.write_all(args.as_bytes()).map_err(|e| e.to_string())?;
        stream.write_all(b"\n").map_err(|e| e.to_string())?;
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
            if data.contains(&b'\n') {
                break;
            }
        }
        Ok(String::from_utf8_lossy(&data).trim().to_string())
    }

    pub fn tune(&mut self, freq_hz: u32) -> Result<String, String> {
        // Only set the frequency. "M PKTUSB" hangs rigctld (no reply) and
        // desyncs the stream, so it is sent once at startup only; the
        // IC-7300 keeps PKTUSB across frequency changes.
        self.cmd(&format!("F {freq_hz}"))?;
        Ok(self.cmd_timeout("f", Duration::from_millis(500)).unwrap_or_default())
    }

    pub fn stop(&mut self) {
        if let Some(s) = self.stream.take() {
            s.shutdown(Shutdown::Both).ok();
        }
        if let Some(mut child) = self.child.take() {
            child.kill().ok();
            let _ = child.wait();
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop();
    }
}
