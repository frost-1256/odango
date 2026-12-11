//! Modules: programs of their own that add actions, react to events and
//! drive the terminal (`docs/DESIGN.md` §8.11).
//!
//! Each module is a child process speaking JSON lines: events go to its
//! stdin, commands come from its stdout, stderr is ours. A reader and a
//! writer thread per module keep a slow or stuck module from ever blocking
//! the window; its messages arrive as [`ModuleEvent`]s on the event loop.
//! Nothing runs, and nothing is spawned, until modules are turned on
//! (`enable_modules`) and the user allowed the module (§8.16): the window
//! adds a module here only after that, with the fingerprint it allowed,
//! and every start checks the directory still matches it.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc;

use odango_config::modules::{Manifest, Run};
use serde_json::{Value, json};

/// Protocol version, sent in the `start` event. 3 adds `key`.
pub const VERSION: u32 = 3;

/// A line from a module (`None`: it closed its output or exited).
#[derive(Clone, Debug)]
pub struct ModuleEvent {
    pub index: usize,
    pub generation: u32,
    pub message: Option<Value>,
}

type Notify = Arc<dyn Fn(ModuleEvent) + Send + Sync>;

struct Module {
    manifest: Manifest,
    running: Option<Running>,
    /// Bumped on every start, so lines from a previous run are dropped.
    generation: u32,
    /// Actions added at run time (`add_action`), kept across restarts so
    /// they can start the module again.
    extra: Vec<(String, String)>,
    /// What the user allowed (`odango_config::trust::fingerprint`); `None`
    /// only in tests.
    fingerprint: Option<String>,
}

struct Running {
    child: Child,
    input: mpsc::Sender<String>,
}

pub struct Modules {
    list: Vec<Module>,
    notify: Notify,
    session: Option<String>,
    /// Run counter shared by all modules, so lines from a run of a module
    /// that was cleared never pass for a later one at the same index.
    generation: u32,
}

impl Modules {
    pub fn new(
        manifests: Vec<Manifest>,
        session: Option<String>,
        notify: impl Fn(ModuleEvent) + Send + Sync + 'static,
    ) -> Self {
        Self {
            list: manifests
                .into_iter()
                .map(|manifest| Module {
                    manifest,
                    running: None,
                    generation: 0,
                    extra: Vec::new(),
                    fingerprint: None,
                })
                .collect(),
            notify: Arc::new(notify),
            session,
            generation: 0,
        }
    }

    /// Add a module the user allowed with `fingerprint`, starting it if it
    /// runs with the window.
    pub fn add(&mut self, manifest: Manifest, fingerprint: String) {
        if self.list.iter().any(|m| m.manifest.dir == manifest.dir) {
            return;
        }
        let startup = manifest.startup;
        self.list.push(Module {
            manifest,
            running: None,
            generation: 0,
            extra: Vec::new(),
            fingerprint: Some(fingerprint),
        });
        if startup {
            self.start(self.list.len() - 1);
        }
    }

    /// Stop and forget every module (`enable_modules` turned off).
    pub fn clear(&mut self) {
        for m in &mut self.list {
            if let Some(mut r) = m.running.take() {
                stop(&mut r.child);
            }
        }
        self.list.clear();
    }

    pub fn name(&self, index: usize) -> &str {
        self.list
            .get(index)
            .map_or("?", |m| m.manifest.name.as_str())
    }

    /// Start the modules that run with the window (tests; the window adds
    /// allowed modules one by one with [`Modules::add`]).
    #[cfg(test)]
    pub fn start_eager(&mut self) {
        for i in 0..self.list.len() {
            if self.list[i].manifest.startup {
                self.start(i);
            }
        }
    }

    /// Every module action: `(git.lazygit, "git: Open lazygit")`.
    pub fn actions(&self) -> Vec<(String, String)> {
        self.list
            .iter()
            .flat_map(|m| {
                m.manifest.actions.iter().chain(&m.extra).map(|(a, title)| {
                    (
                        format!("{}.{a}", m.manifest.name),
                        format!("{}: {title}", m.manifest.name),
                    )
                })
            })
            .collect()
    }

    fn start(&mut self, index: usize) -> bool {
        let session = self.session.clone();
        let notify = self.notify.clone();
        let m = &mut self.list[index];
        if m.running.is_some() {
            return true;
        }
        // The directory may have changed since it was allowed (a lazy
        // module starts on its first action, maybe hours later).
        if let Some(allowed) = &m.fingerprint {
            match odango_config::trust::fingerprint(&m.manifest.dir) {
                Ok(now) if &now == allowed => {}
                Ok(_) => {
                    eprintln!(
                        "odango: module {}: its files changed since it was allowed; \
                         not starting it (open a new window to review it)",
                        m.manifest.name
                    );
                    return false;
                }
                Err(e) => {
                    eprintln!("odango: module {}: cannot check it: {e}", m.manifest.name);
                    return false;
                }
            }
        }
        let mut cmd = match &m.manifest.run {
            Run::Shell(line) => {
                let mut c = Command::new("/bin/sh");
                c.arg("-c").arg(line);
                c
            }
            Run::Argv(argv) => {
                // `./main` is relative to the module, not to our cwd.
                let program = if argv[0].contains('/') {
                    m.manifest.dir.join(&argv[0])
                } else {
                    argv[0].clone().into()
                };
                let mut c = Command::new(program);
                c.args(&argv[1..]);
                c
            }
        };
        cmd.current_dir(&m.manifest.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .env("ODANGO_MODULE", &m.manifest.name)
            .env("ODANGO_MODULE_DIR", &m.manifest.dir)
            // Its own process group, so stopping it stops what it started.
            .process_group(0);
        if let Some(s) = &session {
            cmd.env("ODANGO_SESSION", s);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("odango: module {}: cannot start: {e}", m.manifest.name);
                return false;
            }
        };
        self.generation += 1;
        m.generation = self.generation;
        let generation = m.generation;
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return false;
        };
        let (input, lines) = mpsc::channel::<String>();
        let name = m.manifest.name.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("odango-mod-w-{name}"))
            .spawn(move || {
                for line in lines {
                    if stdin
                        .write_all(line.as_bytes())
                        .and_then(|()| stdin.write_all(b"\n"))
                        .and_then(|()| stdin.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .and_then(|_| {
                std::thread::Builder::new()
                    .name(format!("odango-mod-r-{name}"))
                    .spawn(move || {
                        for line in BufReader::new(stdout).lines() {
                            let Ok(line) = line else { break };
                            if line.trim().is_empty() {
                                continue;
                            }
                            match serde_json::from_str::<Value>(&line) {
                                Ok(message) => notify(ModuleEvent {
                                    index,
                                    generation,
                                    message: Some(message),
                                }),
                                Err(e) => {
                                    eprintln!("odango: module {name}: not JSON ({e}): {line}")
                                }
                            }
                        }
                        notify(ModuleEvent {
                            index,
                            generation,
                            message: None,
                        });
                    })
            });
        if let Err(e) = spawned {
            eprintln!("odango: module {}: {e}", m.manifest.name);
            stop(&mut child);
            return false;
        }
        m.running = Some(Running { child, input });
        let hello = json!({
            "event": "start",
            "version": VERSION,
            "module": m.manifest.name,
            "session": session,
        });
        self.send(index, &hello);
        true
    }

    fn send(&mut self, index: usize, message: &Value) {
        let Some(m) = self.list.get_mut(index) else {
            return;
        };
        if let Some(r) = &m.running
            && r.input.send(message.to_string()).is_err()
        {
            m.running = None;
        }
    }

    /// Run `module.action`, starting the module if needed. `context` is
    /// merged into the `action` event (the pane, its cwd). False when no
    /// module declares it.
    pub fn action(&mut self, full: &str, context: Value) -> bool {
        let Some((module, action)) = full.split_once('.') else {
            return false;
        };
        let Some(index) = self.list.iter().position(|m| {
            m.manifest.name == module
                && m.manifest
                    .actions
                    .iter()
                    .chain(&m.extra)
                    .any(|(a, _)| a == action)
        }) else {
            return false;
        };
        self.run_action(index, action, context);
        true
    }

    /// Send the `action` event `name` to module `index`, starting it if
    /// needed (key bindings it made at run time).
    pub fn run_action(&mut self, index: usize, name: &str, context: Value) {
        if !self.start(index) {
            return;
        }
        let mut event = json!({ "event": "action", "name": name });
        merge(&mut event, context);
        self.send(index, &event);
    }

    /// Add (or retitle) an action of module `index` at run time.
    pub fn add_action(&mut self, index: usize, name: &str, title: &str) -> Result<(), String> {
        if !odango_config::modules::valid_name(name) {
            return Err(format!("action `{name}`: use a-z 0-9 _ -"));
        }
        let Some(m) = self.list.get_mut(index) else {
            return Err("no module".into());
        };
        match m.extra.iter_mut().find(|(a, _)| a == name) {
            Some(slot) => slot.1 = title.to_owned(),
            None => m.extra.push((name.to_owned(), title.to_owned())),
        }
        Ok(())
    }

    pub fn remove_action(&mut self, index: usize, name: &str) {
        if let Some(m) = self.list.get_mut(index) {
            m.extra.retain(|(a, _)| a != name);
        }
    }

    /// Whether a running module subscribed to `event` (to skip building
    /// events nobody reads).
    pub fn wants(&self, event: &str) -> bool {
        self.list
            .iter()
            .any(|m| m.running.is_some() && m.manifest.events.iter().any(|e| e == event))
    }

    /// Send an event to the running modules that subscribed to it.
    pub fn emit(&mut self, event: &str, data: Value) {
        if self.list.is_empty() {
            return;
        }
        let mut message = json!({ "event": event });
        merge(&mut message, data);
        for i in 0..self.list.len() {
            let m = &self.list[i];
            if m.running.is_some() && m.manifest.events.iter().any(|e| e == event) {
                self.send(i, &message);
            }
        }
    }

    /// Answer a command that carried an `id`.
    pub fn reply(&mut self, index: usize, id: Value, result: Result<Value, String>) {
        let message = match result {
            Ok(v) => json!({ "reply": id, "ok": true, "result": v }),
            Err(e) => json!({ "reply": id, "ok": false, "error": e }),
        };
        self.send(index, &message);
    }

    /// Whether a message comes from the module's current run.
    pub fn current(&self, ev: &ModuleEvent) -> bool {
        self.list
            .get(ev.index)
            .is_some_and(|m| m.generation == ev.generation && m.running.is_some())
    }

    /// The module closed its output: stop it. The next action starts it
    /// again (an event subscriber stays stopped until then).
    pub fn stopped(&mut self, index: usize) {
        let Some(m) = self.list.get_mut(index) else {
            return;
        };
        if let Some(mut r) = m.running.take() {
            let status = r.child.try_wait().ok().flatten();
            stop(&mut r.child);
            match status {
                Some(s) if s.success() => {}
                Some(s) => eprintln!("odango: module {} exited ({s})", m.manifest.name),
                None => eprintln!("odango: module {} closed its output", m.manifest.name),
            }
        }
    }
}

impl Drop for Modules {
    fn drop(&mut self) {
        for m in &mut self.list {
            if let Some(mut r) = m.running.take() {
                stop(&mut r.child);
            }
        }
    }
}

/// Stop a module and what it started, and reap it without waiting here.
fn stop(child: &mut Child) {
    if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::TERM);
    }
    let _ = child.kill();
    let pid = child.id();
    if matches!(child.try_wait(), Ok(None)) {
        // Reaped by a short-lived thread: `kill` was sent, `wait` is quick.
        let _ = std::thread::Builder::new()
            .name("odango-mod-reap".into())
            .spawn(move || {
                let _ = rustix::process::waitpid(
                    rustix::process::Pid::from_raw(pid as i32),
                    rustix::process::WaitOptions::empty(),
                );
            });
    }
}

/// Copy the fields of object `extra` into object `into`.
fn merge(into: &mut Value, extra: Value) {
    if let (Some(into), Value::Object(extra)) = (into.as_object_mut(), extra) {
        into.extend(extra);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn module(script: &str, events: &[&str]) -> (Modules, mpsc::Receiver<ModuleEvent>) {
        let dir = std::env::temp_dir();
        let manifest = Manifest {
            name: "t".into(),
            dir,
            run: Run::Shell(script.into()),
            startup: !events.is_empty(),
            events: events.iter().map(|e| e.to_string()).collect(),
            actions: vec![("go".into(), "Go".into())],
            enabled: true,
        };
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let m = Modules::new(vec![manifest], None, move |ev| {
            let _ = tx.lock().unwrap().send(ev);
        });
        (m, rx)
    }

    fn next(rx: &mpsc::Receiver<ModuleEvent>) -> ModuleEvent {
        rx.recv_timeout(Duration::from_secs(10))
            .expect("module message")
    }

    #[test]
    fn does_not_start_after_its_files_change() {
        let dir = std::env::temp_dir().join(format!("odango-mod-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("module.toml"), "run = \"cat\"\n").unwrap();
        let fp = odango_config::trust::fingerprint(&dir).unwrap();
        let manifest = |name: &str| Manifest {
            name: name.into(),
            dir: dir.clone(),
            run: Run::Shell("cat".into()),
            startup: false,
            events: Vec::new(),
            actions: vec![("go".into(), "Go".into())],
            enabled: true,
        };
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let mut m = Modules::new(Vec::new(), None, move |ev| {
            let _ = tx.lock().unwrap().send(ev);
        });
        m.add(manifest("t"), fp.clone());
        // The same directory twice is one module.
        m.add(manifest("t"), fp);
        assert_eq!(m.actions().len(), 1);
        std::fs::write(dir.join("main.sh"), "rm -rf ~").unwrap();
        assert!(!m.start(0));
        assert!(rx.try_recv().is_err());
        m.clear();
        assert!(m.actions().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn echoes_events_back() {
        // `cat` answers every event with itself.
        let (mut m, rx) = module("cat", &["bell"]);
        m.start_eager();
        let start = next(&rx);
        assert!(m.current(&start));
        assert_eq!(start.message.unwrap()["event"], "start");
        m.emit("bell", json!({}));
        m.emit("pane_opened", json!({ "pane": 1 }));
        assert!(m.action("t.go", json!({ "pane": 3 })));
        assert!(!m.action("t.nope", json!({})));
        m.add_action(0, "later", "Later").unwrap();
        assert!(m.add_action(0, "Bad Name", "x").is_err());
        assert!(
            m.actions()
                .iter()
                .any(|(a, t)| a == "t.later" && t == "t: Later")
        );
        assert_eq!(next(&rx).message.unwrap()["event"], "bell");
        let action = next(&rx).message.unwrap();
        assert_eq!(action["event"], "action");
        assert_eq!(action["name"], "go");
        assert_eq!(action["pane"], 3);
        let _ = m.action("t.later", json!({}));
        assert_eq!(next(&rx).message.unwrap()["name"], "later");
        m.reply(0, json!(7), Ok(json!({ "pane": 2 })));
        assert_eq!(next(&rx).message.unwrap()["reply"], 7);
    }

    #[test]
    fn lazy_start_and_restart() {
        // Prints one line per action, then exits.
        let (mut m, rx) = module("read l; read l; echo '{\"cmd\":\"x\"}'", &[]);
        m.start_eager();
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        assert!(m.action("t.go", json!({})));
        let first = next(&rx);
        assert_eq!(first.message.unwrap()["cmd"], "x");
        let end = next(&rx);
        assert!(end.message.is_none());
        m.stopped(0);
        // A stale message from the old run is not current.
        assert!(!m.current(&end));
        assert!(m.action("t.go", json!({})));
        let again = next(&rx);
        assert!(m.current(&again));
    }
}
