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
        "quake" => quake(args.get(1).map_or("quake", String::as_str)),
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        _ => return None,
    })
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
