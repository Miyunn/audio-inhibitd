use std::process::Stdio;
use std::time::Duration;
use tokio::process::Child;
use tokio::signal;
use tokio::time::interval;
use tokio::io::AsyncReadExt;
use tokio::pin;
use tracing::{info, error};
use tracing_subscriber;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
    .without_time()
    .init();

    info!("audio-inhibitd starting...");

    let mut ticker = interval(Duration::from_secs(1));
    let mut inhibitor: Option<Child> = None;
    let ctrl_c = signal::ctrl_c();
    pin!(ctrl_c);

    let mut prev_apps: Vec<String> = Vec::new();

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                match is_audio_playing().await {
                    Ok((true, apps)) => {
                        if apps != prev_apps {
                            info!("Uncorked apps: {:?}", apps);
                            prev_apps = apps.clone();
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
                info!("Received Ctrl-C - cleaning up and exiting");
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

async fn is_audio_playing() -> anyhow::Result<(bool, Vec<String>)> {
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
        let corked = block
            .lines()
            .find(|line| line.trim_start().starts_with("Corked:"))
            .map(|line| line.contains("no"))
            .unwrap_or(false);

        if corked {
            if let Some(bin_line) = block
                .lines()
                .find(|line| line.trim_start().starts_with("application.process.binary ="))
            {
                if let Some(name) = bin_line.split('"').nth(1) {
                    active_apps.push(name.to_string());
                }
            }
        }
    }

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
    if let Some(child) = inhibitor.as_mut() {
        match child.kill().await {
            Ok(_) => {
                *inhibitor = None;
                Ok(())
            }
            Err(e) => {
                error!("Error killing child: {}", e);
                *inhibitor = None;
                Ok(())
            }
        }
    } else {
        Ok(())
    }
}
