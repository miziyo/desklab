use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use labdesk_agent_acp::AgentConfig;
use labdesk_core::{ServerConfig, default_cwd, default_data_dir, random_token, run, strip_verbatim};

mod supervise;

const USAGE: &str = "labdesk                      open labdesk in this PC's browser (starts it when it is not running;
                             a new one keeps its projects in Documents\\labdesk)
labdesk --version            print the version
labdesk --supervise [HOME]   keep the server in HOME\\start.cmd (start.sh) running (see supervise.rs)
labdesk [--port N] [--project DIR]... [--agent PROGRAM] [--model MODEL_ID]
               [--data-dir DIR] [--tailscale-login LOGIN]... [--no-tailscale-auth]
               [--token-login] [--token TOKEN]
               [--approval-mode always-ask|always-ask-cached|write|yolo]

Login: only through Tailscale by default (`tailscale serve` to this port; the PC's own
Tailscale account). --token-login also allows a token (saved in DATA_DIR/token); --token sets it.
Token login is for tests and PCs without Tailscale.

Starts the server on 127.0.0.1. One agent process (default: `omp acp`) serves every session.
--project DIR   a folder new sessions may use; repeat for more (default: current folder).
                --cwd DIR is an old name for the first --project.
--approval-mode is passed to OMP for this app only (default: write = reads and workspace
writes run without asking; shell, network and other tools ask). It applies to every session.";

/// The login token survives restarts, so a phone stays logged in. Stored in the data directory.
fn persistent_token(data_dir: &std::path::Path) -> Result<String> {
    let path = data_dir.join("token");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let t = existing.trim().to_owned();
        if t.len() >= 32 {
            return Ok(t);
        }
    }
    std::fs::create_dir_all(data_dir)?;
    let t = random_token();
    std::fs::write(&path, &t).with_context(|| format!("write {}", path.display()))?;
    Ok(t)
}

fn main() -> Result<()> {
    // The supervisor starts no async runtime: it only waits for the server process.
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--supervise") => return supervise::run(args.next()),
        // Item 4-62 stage 6: an update runs the downloaded program this way before it swaps it in.
        Some("--version") => {
            println!("labdesk {}", labdesk_core::selfupdate::current_version());
            return Ok(());
        }
        _ => {}
    }
    // Item 4-62 stage 6: started by an update outside the supervisor: the old program is still
    // leaving the port. Wait for that (at most 30 s), then start as usual.
    if let Some(port) = std::env::var(labdesk_core::selfupdate::UPDATED_ENV).ok().and_then(|p| p.parse::<u16>().ok()) {
        // SAFETY: no other thread runs yet.
        unsafe { std::env::remove_var(labdesk_core::selfupdate::UPDATED_ENV) };
        std::thread::sleep(std::time::Duration::from_secs(2));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while wait_for_port(port, 0) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let double_click = args.is_empty();
    let result = open_and_serve(args);
    if result.is_ok() && labdesk_core::selfupdate::restart_requested() {
        // The supervisor starts the new program at once.
        std::process::exit(labdesk_core::selfupdate::RESTART_CODE);
    }
    if double_click {
        if let Err(e) = &result {
            // A double-clicked console closes at once: keep the reason on screen.
            eprintln!("labdesk: {e:#}");
            eprintln!("Enter를 누르면 이 창이 닫힙니다.");
            let _ = std::io::stdin().read_line(&mut String::new());
        }
    }
    result
}

fn open_and_serve(mut args: Vec<String>) -> Result<()> {
    // Item 4-62 stage 3 (user, 2026-12-17: "windows의 경우 exe로 열리게"): no arguments means
    // a person double-clicked labdesk.exe: open it in this PC's browser.
    let mut open_when_ready = None;
    if args.is_empty() {
        match open_or_start()? {
            Opened::Done => return Ok(()),
            Opened::ServeHere { project, url } => {
                args = vec!["--project".into(), project.to_string_lossy().into_owned()];
                open_when_ready = Some(url);
            }
        }
    }
    if let Some(url) = open_when_ready {
        std::thread::spawn(move || {
            if wait_for_port(DEFAULT_PORT, 30) {
                let _ = labdesk_core::setup::open_browser(&url);
            }
        });
    }
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(serve(args))
}

/// 4125-4624 is often reserved by Hyper-V on Windows. 8737 is outside the usual ranges, but WinNAT
/// can still reserve a range with it after a restart (seen 2026-12-16: 8667-8766); then the bind
/// fails with error 10013 and a double-click shows that error in its window.
const DEFAULT_PORT: u16 = 8737;

enum Opened {
    /// The browser is open on a labdesk that runs (or was just started at the background).
    Done,
    /// Nothing installed to start: serve from this process, with this project folder.
    ServeHere { project: PathBuf, url: String },
}

/// Something answers on 127.0.0.1:port within `secs` seconds.
fn wait_for_port(port: u16, secs: u64) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        if std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(500)).is_ok() {
            return true;
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

/// Double-click: a running labdesk only gets the browser. An installed one (start.cmd in the
/// data folder) is started the way logon starts it, with no window. Otherwise this process
/// becomes the server, with a project folder in the user's Documents.
fn open_or_start() -> Result<Opened> {
    let data_dir = default_data_dir();
    let key = labdesk_core::setup::local_key(&data_dir).with_context(|| format!("key in {}", data_dir.display()))?;
    let url = labdesk_core::setup::local_url(DEFAULT_PORT, &key);
    if wait_for_port(DEFAULT_PORT, 0) {
        labdesk_core::setup::open_browser(&url).context("open the browser")?;
        return Ok(Opened::Done);
    }
    if data_dir.join(labdesk_core::setup::START_SCRIPT).is_file() {
        let exe = std::env::current_exe().context("own path")?;
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--supervise").arg(&data_dir);
        cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
            cmd.creation_flags(0x0000_0008 | 0x0000_0200 | 0x0800_0000);
        }
        // Its own process group, so closing the terminal that started this does not stop it.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        cmd.spawn().context("start labdesk")?;
        if !wait_for_port(DEFAULT_PORT, 30) {
            bail!("labdesk did not start within 30 s; see {}", data_dir.join("server.log").display());
        }
        labdesk_core::setup::open_browser(&url).context("open the browser")?;
        return Ok(Opened::Done);
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).context("no home folder")?;
    let docs = home.join("Documents");
    let project = if docs.is_dir() { docs.join("labdesk") } else { home.join("labdesk-projects") };
    std::fs::create_dir_all(&project).with_context(|| format!("make {}", project.display()))?;
    Ok(Opened::ServeHere { project, url })
}

async fn serve(cli: Vec<String>) -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,acp=info".into()),
        )
        .init();

    let mut port: u16 = DEFAULT_PORT;
    let mut projects: Vec<PathBuf> = Vec::new();
    let mut program = PathBuf::from("omp");
    let mut model = None;
    let mut token = None;
    let mut data_dir = default_data_dir();
    let mut approval_mode = String::from("write");
    let mut tailscale_logins: Vec<String> = Vec::new();
    let mut tailscale_auth = true;
    let mut token_login = false;
    let mut args = cli.into_iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--port" => port = value()?.parse()?,
            "--cwd" => projects.insert(0, PathBuf::from(value()?)),
            "--project" => projects.push(PathBuf::from(value()?)),
            "--agent" => program = PathBuf::from(value()?),
            "--model" => model = Some(value()?),
            "--token" => {
                token = Some(value()?);
                token_login = true;
            }
            "--token-login" => token_login = true,
            "--data-dir" => {
                // Item 4-62 stage 2: an empty value would put the database in whatever folder
                // the app was started from.
                let v = value()?;
                if v.trim().is_empty() {
                    bail!("--data-dir needs a folder, not an empty value");
                }
                data_dir = PathBuf::from(v);
            }
            "--approval-mode" => approval_mode = value()?,
            "--tailscale-login" => tailscale_logins.push(value()?),
            "--no-tailscale-auth" => tailscale_auth = false,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => bail!("unknown argument {other}\n\n{USAGE}"),
        }
    }

    if !matches!(approval_mode.as_str(), "always-ask" | "always-ask-cached" | "write" | "yolo") {
        bail!("--approval-mode must be always-ask, always-ask-cached, write or yolo");
    }

    if projects.is_empty() {
        projects.push(default_cwd());
    }
    // Absolute paths, checked now: a missing folder fails here, not on a phone later.
    let projects = projects
        .into_iter()
        .map(|p| std::fs::canonicalize(&p).map(strip_verbatim).with_context(|| format!("project folder {}", p.display())))
        .collect::<Result<Vec<_>>>()?;

    let data_dir_for_token = data_dir.clone();
    let mut detect_tailscale_login = false;
    if !tailscale_auth {
        tailscale_logins.clear();
    } else if tailscale_logins.is_empty() {
        // Default: the Tailscale account this PC is logged in with.
        match labdesk_core::own_tailscale_login() {
            Some(login) => tailscale_logins.push(login),
            None => detect_tailscale_login = true,
        }
    }
    if !tailscale_auth && !token_login {
        bail!("--no-tailscale-auth needs --token-login, or nobody can log in");
    }
    if !tailscale_logins.is_empty() {
        tracing::info!("Tailscale login: on for {} account(s)", tailscale_logins.len());
    }
    let token = match (token_login, token) {
        (false, _) => None,
        (true, Some(t)) => Some(t),
        (true, None) => Some(persistent_token(&data_dir_for_token)?),
    };

    // OMP reads labdesk's settings overlay (tools, model roles, context) on top of the user's own config,
    // which labdesk never edits. Files the user already lists stay first.
    let kind = labdesk_core::AgentKind::from_program(&program);
    let mut agent_env = Vec::new();
    if kind.has_config_overlay() {
        let overlay = labdesk_core::omp_overlay_path(&data_dir).to_string_lossy().into_owned();
        let files = match std::env::var("PI_CONFIG_FILES") {
            Ok(existing) if !existing.is_empty() => format!("{existing}{}{overlay}", if cfg!(windows) { ";" } else { ":" }),
            _ => overlay,
        };
        agent_env.push(("PI_CONFIG_FILES".to_owned(), files));
    }

    // Item 4-46: pi as a second agent, through labdesk-pi (installed next to this program),
    // when pi itself is installed (item 4-47: the same check the settings' "찾기" button runs).
    let pi_agent = labdesk_core::harness::pi_config(&data_dir, &projects[0]);

    // Nothing the app starts may outlive it.
    labdesk_agent_acp::contain_child_processes()?;

    run(ServerConfig {
        // Loopback only. Remote access goes through `tailscale serve`.
        addr: SocketAddr::from(([127, 0, 0, 1], port)),
        pi_agent,
        agent_name: program.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "agent".into()),
        // OMP-specific: the approval mode overrides the global OMP setting for this app only.
        agent: AgentConfig {
            program,
            args: vec!["acp".into(), "--approval-mode".into(), approval_mode],
            cwd: projects[0].clone(),
            env: agent_env,
        },
        data_dir,
        projects,
        tailscale_logins,
        detect_tailscale_login,
        model,
        token,
    })
    .await
}
