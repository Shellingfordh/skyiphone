use std::io::{BufRead, IsTerminal, Write};

use anyhow::{bail, Result};

use crate::adb::{emulator_presets, Adb};

/// Prompts for the 6-digit wireless debugging pairing code without terminal echo.
pub fn prompt_pairing_code(endpoint: &str) -> Result<String> {
    let stdin = std::io::stdin();
    eprint!("Enter pairing code for {endpoint}: ");
    std::io::stderr().flush()?;
    if !stdin.is_terminal() {
        let mut line = String::new();
        stdin.lock().read_line(&mut line)?;
        eprintln!();
        return Ok(line.trim().to_owned());
    }

    #[cfg(unix)]
    {
        let fd = std::os::fd::AsRawFd::as_raw_fd(&stdin);
        unsafe {
            let mut orig: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut orig) == 0 {
                let mut noecho = orig;
                noecho.c_lflag &= !libc::ECHO;
                libc::tcsetattr(fd, libc::TCSANOW, &noecho);
                let mut line = String::new();
                let read_res = stdin.lock().read_line(&mut line);
                libc::tcsetattr(fd, libc::TCSANOW, &orig);
                eprintln!();
                read_res?;
                return Ok(line.trim().to_owned());
            }
        }
    }

    let mut line = String::new();
    stdin.lock().read_line(&mut line)?;
    eprintln!();
    Ok(line.trim().to_owned())
}

pub async fn pair_and_optionally_connect(
    adb: &Adb,
    endpoint: &str,
    code: Option<String>,
    connect_endpoint: Option<&str>,
) -> Result<String> {
    let code = match code {
        Some(c) => c,
        None => prompt_pairing_code(endpoint)?,
    };
    let msg = adb.pair(endpoint, &code).await?;
    println!("{msg}");
    if let Some(connect_ep) = connect_endpoint {
        let connected = adb.connect(connect_ep).await?;
        println!("Connected to {connected}");
        return Ok(connected);
    }
    Ok(msg)
}

/// Resolves an `<ip:port>` or emulator preset (`mumu`, `ldplayer`, `nox`, `bluestacks`).
pub async fn connect_target(adb: &Adb, target: &str) -> Result<String> {
    if let Some(endpoints) = emulator_presets(target) {
        let mut errors = Vec::new();
        for ep in endpoints {
            println!("Trying {target} emulator at {ep}...");
            match adb.connect(ep).await {
                Ok(serial) => {
                    println!("Connected to {serial}");
                    return Ok(serial);
                }
                Err(e) => {
                    tracing::debug!("connect {ep}: {e}");
                    errors.push(format!("{ep}: {e}"));
                }
            }
        }
        bail!(
            "could not connect to {target} emulator on any known port:\n  {}",
            errors.join("\n  ")
        );
    }
    let serial = adb.connect(target).await?;
    println!("Connected to {serial}");
    Ok(serial)
}
