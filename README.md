**English** · [한국어](README.ko.md) · [日本語](README.ja.md)

# desk lab

desk lab is a research desk that runs AI coding agents on your own PC. You talk to the agent in your
browser, at the PC or from your phone. The agent works in your project folders on that PC.

It is made for researchers who do not want to set up terminals and config files. A setup screen
connects the agents, the phone access and the project folders with buttons.

The program and its data folder are named `labdesk`.

> **Preview.** This is an early release. The Windows build is used every day. The macOS and Linux
> builds pass the unit tests on every release, but they have seen little real use so far.

## What it does

- **Agents**: Claude Code, Codex and pi. Each one runs on your PC with your own login
  (see [Agents and their terms](#agents-and-their-terms)).
- **Sessions**: many conversations at once, each in a project folder. Upload files, look at the
  files the agent made, and go back to any earlier session.
- **Phone access**: open the same sessions on your phone through [Tailscale](https://tailscale.com).
  No port is opened to the internet.
- **Turn review**: a second model can check the agent's answer and show what it found.
- **Goal loop**: give a goal, and the agent works on it step by step until it is done or the budget
  runs out.
- **PowerPoint**: view slides in the app and click or drag to mark the parts the agent must change.
- **Reports**: export a session as HTML or Markdown.
- **Updates**: desk lab tells you when a new release is out and updates itself with one button.
- **Add-ons (off until you set them)**: research wiki, backup to a folder outside the PC
  (OneDrive, Dropbox, USB disk, NAS), explainer videos.

The screen is in English and Korean. It follows your browser language, and you can change it in
the settings. The agent answers in the language of your message.

## Install

### Windows

1. Download `labdesk-windows-x86_64.zip` from the [latest release](../../releases/latest).
2. Unzip it into a folder of your own, for example `C:\desklab`.
3. Double-click `labdesk.exe`. Your browser opens the setup screen.
4. In the setup screen, do these steps:
   1. Connect an agent. Press **Install** if it is not on the PC, then log in in the window that
      opens.
   2. Turn on phone access (optional). Install Tailscale and log in, then press
      **Turn on phone access** and scan the QR code with your phone.
   3. Add your project folders.
   4. Turn on **Start labdesk when you sign in to the PC** if you want desk lab to run all the
      time. You need it for phone access.

You can open the setup screen again from ⚙ settings › **Show setup screen again**.

### macOS and Linux (preview)

1. Download the zip for your system from the [latest release](../../releases/latest)
   (`labdesk-macos-aarch64.zip` for Apple silicon, `labdesk-linux-x86_64.zip`).
2. Unzip it and run `./labdesk` from a terminal in that folder.
3. Follow the setup screen as on Windows.

The programs are not signed. On macOS, if the system blocks them, run
`xattr -d com.apple.quarantine labdesk*` in that folder once.

### Build from source

You need [Rust](https://www.rust-lang.org/tools/install) (stable, edition 2024).

```sh
cargo build --release
./target/release/labdesk        # Windows: target\release\labdesk.exe
```

Run `labdesk --help` for the command-line options.

## Where your data is

- App data (sessions, settings, logs): `%USERPROFILE%\.labdesk` on Windows,
  `~/.local/share/labdesk` on macOS and Linux.
- New projects: `Documents\labdesk` (or `~/labdesk-projects`), unless you add other folders.

desk lab listens only on `127.0.0.1`. Two ways in:

- On the PC: a key that works only on this PC (the setup screen opens with it).
- On other devices: your Tailscale login, through `tailscale serve`.

desk lab sends nothing to the developer. It asks GitHub for new releases every few hours. The
agents talk to their own services under your login.

## Agents and their terms

desk lab starts the agent programs that you install. It does not read, store or pass on your
logins. Each agent logs in through its own official flow, for example `claude auth login` for Claude
Code and `codex login` for Codex. desk lab runs Claude Code as it is and does not change it.

**You are responsible for following the terms of each service you use.**

The pi install button offers a ChatGPT login or an API key. It does not offer a Claude
subscription login.

## License

[MIT](LICENSE). You may use, change and share desk lab, also in your own projects.

desk lab includes code and fonts from other projects under their own licenses. See
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
