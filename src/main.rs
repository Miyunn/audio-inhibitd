use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::pin;
use tokio::process::Child;
use tokio::signal;
#[cfg(unix)]
use tokio::signal::unix::{signal as unix_signal, SignalKind};
use tokio::time::sleep;
use tracing::{error, info, warn};

fn load_ignored_apps() -> Vec<String> {
    std::env::var("IGNORED_APPS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

async fn update_inhibit_state(
    ignored_apps: &[String],
    inhibitor: &mut Option<Child>,
    prev_apps: &mut Vec<String>,
) {
    // Reap inhibitor if it exited unexpectedly so it can be respawned.
    if let Some(child) = inhibitor.as_mut() {
        match child.try_wait() {
            Ok(Some(status)) => {
                warn!("Inhibitor exited unexpectedly with status: {}", status);
                *inhibitor = None;
            }
            Ok(None) => {}
            Err(e) => {
                error!("Failed to check inhibitor status: {}", e);
                *inhibitor = None;
            }
        }
    }

    match is_audio_playing(ignored_apps).await {
        Ok((true, apps)) => {
            if apps != *prev_apps {
                info!("Uncorked apps: {:?}", apps);
                *prev_apps = apps;
            }

            if inhibitor.is_none() {
                match spawn_inhibitor_process().await {
                    Ok(child) => *inhibitor = Some(child),
                    Err(e) => error!("Failed to spawn inhibitor: {}", e),
                }
            }
        }
        Ok((false, _)) => {
            if !prev_apps.is_empty() {
                info!("No audio - releasing inhibitor");
                prev_apps.clear();
            }

            if inhibitor.is_some() {
                if let Err(e) = kill_child(inhibitor).await {
                    error!("Error killing sleep inhibitor: {}", e);
                }
            }
        }
        Err(e) => {
            error!("Error checking audio: {}", e);
        }
    }
}

fn spawn_pactl_subscribe() -> anyhow::Result<Child> {
    let mut cmd = tokio::process::Command::new("pactl");
    cmd.arg("subscribe")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    Ok(cmd.spawn()?)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().without_time().init();

    let ignored_apps = load_ignored_apps();
    if !ignored_apps.is_empty() {
        info!("Ignoring apps: {:?}", ignored_apps);
    }

    info!("audio-inhibitd starting...");

    let mut inhibitor: Option<Child> = None;
    let mut prev_apps: Vec<String> = Vec::new();
    let ctrl_c = signal::ctrl_c();
    pin!(ctrl_c);

    #[cfg(unix)]
    let mut sigterm = unix_signal(SignalKind::terminate())?;

    // Check current state once on startup before waiting for events.
    update_inhibit_state(&ignored_apps, &mut inhibitor, &mut prev_apps).await;

    'outer: loop {
        let mut subscriber = match spawn_pactl_subscribe() {
            Ok(child) => Some(child),
            Err(e) => {
                error!("Failed to spawn `pactl subscribe`: {} - retrying in 2s", e);
                tokio::select! {
                    _ = sleep(Duration::from_secs(2)) => continue,
                    _ = &mut ctrl_c => {
                        info!("Received SIGINT - cleaning up and exiting");
                        break;
                    }
                    _ = sigterm.recv(), if cfg!(unix) => {
                        info!("Received SIGTERM - cleaning up and exiting");
                        break;
                    }
                }
            }
        };

        let stdout = subscriber
            .as_mut()
            .and_then(|c| c.stdout.take())
            .expect("stdout piped");
        let mut lines = BufReader::new(stdout).lines();

        loop {
            tokio::select! {
                line = lines.next_line() => {
                    match line {
                        Ok(Some(text)) => {
                            if text.contains("sink-input") {
                                update_inhibit_state(&ignored_apps, &mut inhibitor, &mut prev_apps).await;
                            }
                        }
                        Ok(None) => {
                            warn!("`pactl subscribe` exited - reconnecting in 2s");
                            break;
                        }
                        Err(e) => {
                            error!("Error reading from `pactl subscribe`: {} - reconnecting in 2s", e);
                            break;
                        }
                    }
                }
                _ = &mut ctrl_c => {
                    info!("Received SIGINT - cleaning up and exiting");
                    let _ = kill_child(&mut subscriber).await;
                    break 'outer;
                }
                _ = sigterm.recv(), if cfg!(unix) => {
                    info!("Received SIGTERM - cleaning up and exiting");
                    let _ = kill_child(&mut subscriber).await;
                    break 'outer;
                }
            }
        }

        let _ = kill_child(&mut subscriber).await;

        tokio::select! {
            _ = sleep(Duration::from_secs(2)) => {}
            _ = &mut ctrl_c => {
                info!("Received SIGINT - cleaning up and exiting");
                break;
            }
            _ = sigterm.recv(), if cfg!(unix) => {
                info!("Received SIGTERM - cleaning up and exiting");
                break;
            }
        }
    }

    if let Err(e) = kill_child(&mut inhibitor).await {
        error!("Error killing inhibitor during shutdown: {}", e);
    }

    info!("audio-inhibitd stopped");
    Ok(())
}

async fn is_audio_playing(ignored_apps: &[String]) -> anyhow::Result<(bool, Vec<String>)> {
    let mut cmd = tokio::process::Command::new("pactl");
    cmd.arg("list").arg("sink-inputs");
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::null());

    let mut child = cmd.spawn()?;
    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut buf = String::new();
    stdout.read_to_string(&mut buf).await.ok();
    let _ = child.wait().await;

    let mut active_apps = Vec::new();

    // Split into sink input sections
    for block in buf.split("\n\n").filter(|b| b.contains("Sink Input #")) {
        let uncorked = block
            .lines()
            .find(|line| line.trim_start().starts_with("Corked:"))
            .map(|line| line.contains("no"))
            .unwrap_or(false);

        if uncorked {
            let name = block
                .lines()
                .find(|line| line.trim_start().starts_with("application.process.binary ="))
                .or_else(|| {
                    block
                        .lines()
                        .find(|line| line.trim_start().starts_with("application.name ="))
                })
                .and_then(|line| line.split('"').nth(1))
                .unwrap_or("unknown");

            let name_lower = name.to_ascii_lowercase();
            if !ignored_apps.iter().any(|ignored| ignored == &name_lower) {
                active_apps.push(name.to_string());
            }
        }
    }

    active_apps.sort();
    active_apps.dedup();

    Ok((!active_apps.is_empty(), active_apps))
}

async fn spawn_inhibitor_process() -> anyhow::Result<Child> {
    let mut cmd = tokio::process::Command::new("systemd-inhibit");
    cmd.arg("--what=sleep")
        .arg("--why=Audio playing")
        .arg("--mode=block")
        .arg("sleep")
        .arg("infinity")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let child = cmd.spawn()?;
    Ok(child)
}

async fn kill_child(child_opt: &mut Option<Child>) -> anyhow::Result<()> {
    if let Some(mut child) = child_opt.take() {
        if let Err(e) = child.kill().await {
            error!("Error killing child: {}", e);
        }
        if let Err(e) = child.wait().await {
            error!("Error reaping child: {}", e);
        }
    }
    Ok(())
}
