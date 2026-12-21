# audio-inhibitd

A lightweight Rust daemon that prevents Linux from going to sleep while audio is playing, using `pactl` to detect active (uncorked) streams and `systemd-inhibit` to block sleep.

Useful for apps like `spotify-launcher` that don't always inhibit sleep on their own.

## Requirements

- Linux with **systemd** (`systemd-inhibit`)
- **PulseAudio** or **PipeWire** with `pipewire-pulse` (`pactl`)
- **Rust / Cargo** (to build from source)

## Build & Install

```sh
cargo build --release
install -Dm755 target/release/audio-inhibitd ~/.local/bin/audio-inhibitd
```

## Run as a systemd user service

Copy [audio-inhibitd.service](audio-inhibitd.service) to your systemd user directory and enable it:

```sh
install -Dm644 audio-inhibitd.service ~/.config/systemd/user/audio-inhibitd.service
systemctl --user daemon-reload
systemctl --user enable --now audio-inhibitd.service
```

Check status and logs:

```sh
systemctl --user status audio-inhibitd.service
journalctl --user -u audio-inhibitd.service -f
```

## Configuration

### Ignoring apps

Set the `IGNORED_APPS` environment variable to a comma-separated, case-insensitive list of `application.process.binary` names to ignore (for example, apps that already inhibit sleep themselves):

```sh
IGNORED_APPS=discord cargo run
```

In `~/.config/systemd/user/audio-inhibitd.service`, add it under `[Service]`:

```ini
Environment=IGNORED_APPS=discord
```

Then reload and restart the service:

```sh
systemctl --user daemon-reload
systemctl --user restart audio-inhibitd.service
```

To see the exact binary names reported by your audio server:

```sh
pactl list sink-inputs | grep application.process.binary
```

## License

See [LICENSE](LICENSE).
