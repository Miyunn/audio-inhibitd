use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::pin;
use tokio::process::Child;
use tokio::signal;
#[cfg(unix)]
use tokio::signal::unix::{signal as unix_signal, SignalKind};
use tokio::time::interval;
use tracing::{error, info, warn};

fn load_ignored_apps() -> Vec<String> {
    std::env::var("IGNORED_APPS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().without_time().init();

    let ignored_apps = load_ignored_apps();
    if !ignored_apps.is_empty() {
        info!("Ignoring apps: {:?}", ignored_apps);
    }

    info!("audio-inhibitd starting...");

    let mut ticker = interval(Duration::from_secs(1));
    let mut inhibitor: Option<Child> = None;
    let ctrl_c = signal::ctrl_c();
    pin!(ctrl_c);

    #[cfg(unix)]
    let mut sigterm = unix_signal(SignalKind::terminate())?;

    let mut prev_apps: Vec<String> = Vec::new();

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                // Reap inhibitor if it exited unexpectedly so it can be respawned.
                if let Some(child) = inhibitor.as_mut() {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            warn!("Inhibitor exited unexpectedly with status: {}", status);
                            inhibitor = None;
                        }
                        Ok(None) => {}
                        Err(e) => {
                            error!("Failed to check inhibitor status: {}", e);
                            inhibitor = None;
                        }
                    }
                }

                match is_audio_playing(&ignored_apps).await {
                    Ok((true, apps)) => {
                        if apps != prev_apps {
                            info!("Uncorked apps: {:?}", apps);
                            prev_apps = apps;
                        }

                        if inhibitor.is_none() {
                            match spawn_inhibitor_process().await {
                                Ok(child) => inhibitor = Some(child),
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
                            if let Err(e) = kill_inhibitor(&mut inhibitor).await {
                                error!("Error killing sleep inhibitor: {}", e);
                            }
                        }
                    }
                    Err(e) => {
                        error!("Error checking audio: {}", e);
                    }
                }
            }
            _ = &mut ctrl_c => {
                info!("Received SIGINT - cleaning up and exiting");
                if let Err(e) = kill_inhibitor(&mut inhibitor).await {
                    error!("Error killing inhibitor during shutdown: {}", e);
                }
                break;
            }
            _ = sigterm.recv(), if cfg!(unix) => {
                info!("Received SIGTERM - cleaning up and exiting");
                if let Err(e) = kill_inhibitor(&mut inhibitor).await {
                    error!("Error killing inhibitor during shutdown: {}", e);
                }
                break;
            }
        }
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
            if let Some(bin_line) = block
                .lines()
                .find(|line| line.trim_start().starts_with("application.process.binary ="))
            {
                if let Some(name) = bin_line.split('"').nth(1) {
                    let name_lower = name.to_ascii_lowercase();
                    if !ignored_apps.iter().any(|ignored| ignored == &name_lower) {
                        active_apps.push(name.to_string());
                    }
                }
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

async fn kill_inhibitor(inhibitor: &mut Option<Child>) -> anyhow::Result<()> {
    if let Some(mut child) = inhibitor.take() {
        if let Err(e) = child.kill().await {
            error!("Error killing child: {}", e);
        }
        if let Err(e) = child.wait().await {
            error!("Error reaping child: {}", e);
        }
    }
    Ok(())
}
