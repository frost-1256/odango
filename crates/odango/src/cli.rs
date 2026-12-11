//! The command line besides opening a window: `odango server`, `attach`,
//! `ls` and `cli` (sessions, `docs/DESIGN.md` §5.2).

use std::error::Error;

use odango_config::Config;
use odango_mux::session;

pub const USAGE: &str = "\
usage:
  odango                       open a window
  odango -s NAME               open a window on session NAME (started if needed)
  odango --dropdown            open a dropdown window (Quake style)
  odango quake [NAME]          toggle the dropdown window: close it if it is
                               open, else open it (the shell keeps running in
                               session NAME, \"quake\" by default)
  odango attach [NAME]         session NAME in this terminal (Ctrl+\\ d detaches)
  odango ls                    list the running sessions
  odango settings              edit the config file in a full-screen TUI
  odango themes [--light|--dark]
                               list the themes with their colors
  odango modules               list the modules and whether they may run
  odango modules allow NAME    allow module NAME as its files are now
  odango modules revoke NAME   take that back (`--all`: every module)
  odango cli [-s NAME] COMMAND control a session:
      list                     tabs and panes
      send-text [-p PANE] TEXT type TEXT into a pane
      capture [-p PANE]        print a pane's screen
      split [-p PANE] [right|down]
      new-tab
      focus PANE
      kill-pane [-p PANE]
      kill-session
  odango server NAME           run a session server (started for you)

Without -s, `cli` means the session it runs in ($ODANGO_SESSION), else
`default`; without -p, the pane it runs in ($ODANGO_PANE), else the focused one.";

pub const DEFAULT_SESSION: &str = "default";

fn check_name(name: &str) -> Result<&str, Box<dyn Error>> {
    if session::valid_name(name) {
        Ok(name)
    } else {
        Err(format!("bad session name `{name}` (letters, digits, - _ . only)").into())
    }
}

/// Run a subcommand; `None` if `args` (without the program name) is not one.
pub fn run(args: &[String]) -> Option<Result<(), Box<dyn Error>>> {
    let first = args.first()?.as_str();
    Some(match first {
        "server" => server(args.get(1).map_or(DEFAULT_SESSION, String::as_str)),
        "attach" | "a" => check_name(args.get(1).map_or(DEFAULT_SESSION, String::as_str))
            .and_then(crate::tui::run),
        "ls" => {
            for name in session::list_sessions() {
                println!("{name}");
            }
            Ok(())
        }
        "cli" => cli(&args[1..]),
        "settings" | "config" => crate::settings::run(),
        "themes" | "list-themes" => {
            list_themes(args.get(1).map(String::as_str));
            Ok(())
        }
        "modules" => modules(&args[1..]),
        "quake" => quake(args.get(1).map_or("quake", String::as_str)),
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        _ => return None,
    })
}

/// Every theme with a swatch of its colors: background with foreground
/// text, then the 16 ANSI colors.
fn list_themes(filter: Option<&str>) {
    use std::fmt::Write as _;
    let names = odango_config::theme_names();
    let width = names.iter().map(|n| n.chars().count()).max().unwrap_or(0);
    let mut out = String::new();
    for name in names {
        let Some(p) = odango_config::theme(&name) else {
            continue;
        };
        let light = odango_config::themes::is_light(&p);
        match filter {
            Some("--light") if !light => continue,
            Some("--dark") if light => continue,
            _ => {}
        }
        let bg = |c: odango_config::Rgb| format!("\x1b[48;2;{};{};{}m", c.0, c.1, c.2);
        let fg = |c: odango_config::Rgb| format!("\x1b[38;2;{};{};{}m", c.0, c.1, c.2);
        let _ = write!(
            out,
            "{name:width$}  {}  {}{} Aa {}\x1b[0m ",
            if light { "light" } else { "dark " },
            bg(p.background),
            fg(p.foreground),
            fg(p.cursor) + "█",
        );
        for c in p.ansi {
            out += &bg(c);
            out += "  ";
        }
        out += "\x1b[0m\n";
    }
    print!("{out}");
}

/// `odango modules`: what is installed and what may run (§8.16).
fn modules(args: &[String]) -> Result<(), Box<dyn Error>> {
    use odango_config::trust::{Trust, fingerprint, store_path};
    let dir = Config::path()
        .and_then(|p| odango_config::modules::dir_for(&p))
        .ok_or("no config directory")?;
    let store = store_path().ok_or("no state directory ($XDG_STATE_HOME or $HOME)")?;
    let mut trust = Trust::load(&store);
    let (found, warnings) = odango_config::modules::discover_all(&dir);
    for w in warnings {
        eprintln!("odango: {w}");
    }
    let find = |name: &str| {
        found
            .iter()
            .find(|m| m.name == name)
            .ok_or_else(|| format!("no module `{name}` in {}", dir.display()))
    };
    match args.first().map(String::as_str) {
        None | Some("list") => {
            if !Config::load().enable_modules {
                println!("modules are off (set `enable_modules = true` to use them)");
            }
            if found.is_empty() {
                println!("no modules in {}", dir.display());
            }
            for m in &found {
                let state = match fingerprint(&m.dir) {
                    Err(e) => format!("cannot check: {e}"),
                    Ok(fp) if trust.is_allowed(&m.dir, &fp) => "allowed".into(),
                    Ok(_) if trust.knows(&m.dir) => "changed since allowed (asks again)".into(),
                    Ok(_) => "not allowed yet (asks when a window opens)".into(),
                };
                let off = if m.enabled { "" } else { ", disabled" };
                println!("{:12} {state}{off}", m.name);
            }
            Ok(())
        }
        Some("allow") => {
            let name = args.get(1).ok_or("usage: odango modules allow NAME")?;
            let m = find(name)?;
            let fp = fingerprint(&m.dir)?;
            trust.allow(&m.dir, &fp);
            trust.save(&store)?;
            let run = match &m.run {
                odango_config::modules::Run::Shell(line) => line.clone(),
                odango_config::modules::Run::Argv(argv) => argv.join(" "),
            };
            println!("allowed {} ({}: {run})", m.name, m.dir.display());
            Ok(())
        }
        Some("revoke") => match args.get(1).map(String::as_str) {
            Some("--all") => {
                Trust::default().save(&store)?;
                println!("no module is allowed now");
                Ok(())
            }
            Some(name) => {
                let m = find(name)?;
                if trust.revoke(&m.dir) {
                    trust.save(&store)?;
                    println!(
                        "{} is not allowed now (running windows keep it until closed)",
                        m.name
                    );
                } else {
                    println!("{} was not allowed", m.name);
                }
                Ok(())
            }
            None => Err("usage: odango modules revoke NAME|--all".into()),
        },
        Some(other) => Err(format!("unknown `modules {other}` (list, allow, revoke)").into()),
    }
}

fn server(name: &str) -> Result<(), Box<dyn Error>> {
    let name = check_name(name)?;
    let config = Config::load();
    crate::enable_shell_integration(&config);
    session::serve(
        name,
        session::ServerOptions {
            shell: config.shell.map(Into::into),
        },
    )?;
    Ok(())
}

/// The pid file through which `odango quake` finds the open dropdown.
pub(crate) fn quake_pid_file(name: &str) -> std::path::PathBuf {
    session::socket_dir().join(format!("quake-{name}.pid"))
}

/// Whether `pid` is the dropdown window (not some reused pid).
fn is_dropdown(pid: u32) -> bool {
    let cmdline = std::fs::read_to_string(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    cmdline.split('\0').any(|a| a == "--dropdown")
}

/// Toggle the dropdown window: close it if it is open, else open one. The
/// shell keeps running in session `name` between toggles (the window only
/// attaches to it, like any `odango -s` window).
fn quake(name: &str) -> Result<(), Box<dyn Error>> {
    let name = check_name(name)?;
    let pid_file = quake_pid_file(name);
    if let Ok(text) = std::fs::read_to_string(&pid_file)
        && let Ok(pid) = text.trim().parse::<u32>()
        && let Some(pid) = rustix::process::Pid::from_raw(pid as i32)
        && is_dropdown(pid.as_raw_pid() as u32)
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        return Ok(());
    }
    // Not open: open it (the session server is started by the window itself).
    let exe = std::env::current_exe()?;
    std::process::Command::new(exe)
        .arg("--dropdown")
        .arg("-s")
        .arg(name)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    Ok(())
}

fn cli(args: &[String]) -> Result<(), Box<dyn Error>> {
    let env_session = std::env::var("ODANGO_SESSION").ok();
    let mut session = None;
    let mut pane = None;
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-s" | "--session" => session = Some(it.next().ok_or("-s: no session name")?.clone()),
            "-p" | "--pane" => pane = Some(it.next().ok_or("-p: no pane id")?.clone()),
            _ => rest.push(a.clone()),
        }
    }
    let name = session
        .clone()
        .or_else(|| env_session.clone())
        .unwrap_or_else(|| DEFAULT_SESSION.into());
    check_name(&name)?;
    // Inside a pane of this session, commands mean that pane.
    if pane.is_none() && env_session.as_deref() == Some(name.as_str()) {
        pane = std::env::var("ODANGO_PANE").ok();
    }
    let Some(command) = rest.first().cloned() else {
        return Err(USAGE.into());
    };
    let pane = pane.unwrap_or_default();
    // Normalized for the server: [command, pane ("" = focused), argument].
    let request = match command.as_str() {
        "list" | "new-tab" | "kill-session" => vec![command],
        "send-text" => {
            let text = rest.get(1).ok_or("send-text: no text")?;
            vec![command, pane, text.clone()]
        }
        "capture" | "kill-pane" => vec![command, pane],
        "split" => vec![
            command,
            pane,
            rest.get(1).cloned().unwrap_or_else(|| "right".into()),
        ],
        "focus" => {
            let target = rest.get(1).cloned().ok_or("focus: which pane?")?;
            vec![command, target]
        }
        other => return Err(format!("unknown command `{other}`\n\n{USAGE}").into()),
    };
    let out = session::command(&name, request)?;
    print!("{out}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quake_pid_file_names() {
        let file = quake_pid_file("quake").to_string_lossy().into_owned();
        assert!(file.ends_with("/quake-quake.pid"), "{file}");
    }

    #[test]
    fn our_own_process_is_not_the_dropdown() {
        // This test process has no `--dropdown` in its command line.
        assert!(!is_dropdown(std::process::id()));
    }
}
