//! The command line besides opening a window: `odango server`, `attach`,
//! `ls` and `cli` (sessions, `docs/DESIGN.md` §5.2).

use std::error::Error;

use odango_config::Config;
use odango_mux::session;

pub const USAGE: &str = "\
usage:
  odango                       open a window
  odango -s NAME               open a window on session NAME (started if needed)
  odango attach [NAME]         session NAME in this terminal (Ctrl+\\ d detaches)
  odango ls                    list the running sessions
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
