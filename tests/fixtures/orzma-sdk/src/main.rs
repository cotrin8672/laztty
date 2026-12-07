use anyhow::{Context, Result, ensure};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    crossterm::{
        event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
        execute,
        terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
    },
    layout::Rect,
    widgets::Paragraph,
};
use ratatui_orzma::{
    KeyChord, Orzma, OrzmaBackend, RpcError, Webview, WebviewHandle, WebviewInstance, WebviewWidget,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cell::Cell,
    collections::BTreeMap,
    env, fs,
    io::{self, Stdout},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Command {
    Register {
        name: String,
        #[serde(flatten)]
        page: Page,
        #[serde(default = "interactive")]
        interactive: bool,
        #[serde(default)]
        bridge: bool,
        #[serde(default)]
        preload: Vec<String>,
        #[serde(default)]
        forward_keys: Vec<String>,
    },
    NewInstance {
        handle: String,
        name: String,
    },
    Mount {
        instance: String,
        row: u16,
        col: u16,
        rows: u16,
        cols: u16,
    },
    Unmount {
        instance: String,
    },
    TryForeignMount {
        id: String,
    },
    Focus {
        instance: String,
    },
    FocusPair {
        first: String,
        second: String,
    },
    Blur,
    ForwardKeys {
        handle: String,
        keys: Vec<String>,
    },
    Navigate {
        instance: String,
        navigation: Navigation,
    },
    Emit {
        handle: String,
        event: String,
        payload: Value,
    },
    ReadEvents {
        handle: String,
    },
    ReadFocus {
        handle: String,
    },
    ReadUrls {
        handle: String,
    },
    ReadKeys,
    Status,
    Quit,
}

fn interactive() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Page {
    Directory { entry: String },
    Inline { html: String },
    Url { url: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Navigation {
    To(String),
    Back,
    Forward,
    Reload,
}

fn key_chords(keys: &[String]) -> Result<Vec<KeyChord>> {
    keys.iter()
        .map(|name| {
            let code = if let Some(key) = name.strip_prefix('f').and_then(|s| s.parse::<u8>().ok())
            {
                ensure!((1..=12).contains(&key), "expected F1 through F12");
                KeyCode::F(key)
            } else {
                let mut chars = name.chars();
                let key = chars.next().context("empty key")?;
                ensure!(
                    chars.next().is_none(),
                    "expected a character or a function key"
                );
                KeyCode::Char(key)
            };
            Ok(KeyChord {
                mods: KeyModifiers::NONE,
                code,
            })
        })
        .collect()
}

struct Placement {
    handle: WebviewHandle,
    extra: Option<WebviewInstance>,
    rect: Option<Rect>,
    compositing: Rc<Cell<Option<bool>>>,
    urls: Arc<Mutex<Vec<String>>>,
}

impl Placement {
    fn id(&self) -> String {
        match &self.extra {
            Some(instance) => instance.id(),
            None => self.handle.instance_id(),
        }
    }

    fn status(&self) -> Value {
        json!({
            "handle": self.handle.handle_id(),
            "instance": self.id(),
            "rect": self.rect.map(|r| [r.y, r.x, r.height, r.width]),
            "compositing": self.compositing.get(),
        })
    }

    fn focus(&self) -> Result<()> {
        match &self.extra {
            Some(instance) => instance.focus()?,
            None => self.handle.focus()?,
        }
        Ok(())
    }

    fn navigate(&self, navigation: Navigation) -> Result<()> {
        match (&self.extra, navigation) {
            (Some(instance), Navigation::To(url)) => instance.navigate(url)?,
            (Some(instance), Navigation::Back) => instance.go_back()?,
            (Some(instance), Navigation::Forward) => instance.go_forward()?,
            (Some(instance), Navigation::Reload) => instance.reload()?,
            (None, Navigation::To(url)) => self.handle.navigate(url)?,
            (None, Navigation::Back) => self.handle.go_back()?,
            (None, Navigation::Forward) => self.handle.go_forward()?,
            (None, Navigation::Reload) => self.handle.reload()?,
        }
        Ok(())
    }
}

type Placements = BTreeMap<String, Placement>;
type Backend = OrzmaBackend<CrosstermBackend<Stdout>>;

fn publish(case: &Path, name: &str, message: &Value) -> Result<()> {
    let temporary = case.join(format!("{name}.tmp"));
    fs::write(&temporary, serde_json::to_vec(message)?)?;
    fs::rename(&temporary, case.join(name))?;
    Ok(())
}

fn receive(path: &Path) -> Result<Option<Value>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    fs::remove_file(path)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn registration<'a>(views: &'a Placements, name: &str) -> Result<&'a WebviewHandle> {
    views
        .get(name)
        .filter(|view| view.extra.is_none())
        .map(|view| &view.handle)
        .context("unknown registration")
}

fn try_foreign_mount(root: &Path, id: String) -> Result<Value> {
    // The second connection inherits the pane token but owns no registrations.
    // Its backend draws into a sink so it leaves the caller's terminal cells alone.
    let other = Orzma::connect()?;
    let mut terminal = Terminal::new(OrzmaBackend::new(CrosstermBackend::new(io::sink()), &other))?;
    terminal.draw(|frame| {
        frame.render_stateful_widget(
            WebviewWidget::new(id),
            Rect::new(1, 1, 16, 4),
            &mut *other.frame(),
        );
    })?;
    // A direct registration reply on the same socket follows the attempted mount.
    let witness = other.register(Webview::dir(root, "form.html"))?;
    Ok(json!({"witness": witness.handle_id()}))
}

fn command(
    orzma: &Orzma,
    root: &Path,
    views: &mut Placements,
    keys: &mut Vec<Value>,
    input: Command,
) -> Result<Value> {
    match input {
        Command::Register {
            name,
            page,
            interactive,
            bridge,
            preload,
            forward_keys,
        } => {
            ensure!(!views.contains_key(&name), "name already in use");
            let (page, bridged, remote) = match page {
                Page::Directory { entry } => (Webview::dir(root, entry), true, false),
                Page::Inline { html } => (Webview::inline(html), true, false),
                Page::Url { url } => (Webview::url(url), bridge, true),
            };
            let mut page = page
                .interactive(interactive)
                .preload(preload)
                .forward_keys(key_chords(&forward_keys)?);
            if bridged {
                page = page
                    .on("echo", |payload: Value| Ok(payload))
                    .on("reject", |(): ()| -> std::result::Result<(), RpcError> {
                        Err(RpcError::new("fixture rejected the request"))
                    })
                    .add_event::<Value>("from-page");
            }
            let urls = Arc::new(Mutex::new(Vec::new()));
            if bridged && remote {
                let urls = Arc::clone(&urls);
                page = page.on("urlChanged", move |payload: Value| {
                    let url = payload["url"]
                        .as_str()
                        .ok_or_else(|| RpcError::new("missing URL"))?;
                    urls.lock().unwrap().push(url.to_owned());
                    Ok(())
                });
            }
            let handle = orzma.register(page)?;
            let placement = Placement {
                handle,
                extra: None,
                rect: None,
                compositing: Rc::default(),
                urls,
            };
            let status = placement.status();
            views.insert(name, placement);
            Ok(status)
        }
        Command::NewInstance { handle, name } => {
            ensure!(!views.contains_key(&name), "name already in use");
            let original = views
                .get(&handle)
                .filter(|view| view.extra.is_none())
                .context("unknown registration")?;
            let extra = original.handle.new_instance()?;
            let placement = Placement {
                handle: original.handle.clone(),
                extra: Some(extra),
                rect: None,
                compositing: Rc::default(),
                urls: Arc::clone(&original.urls),
            };
            let status = placement.status();
            views.insert(name, placement);
            Ok(status)
        }
        Command::Mount {
            instance,
            row,
            col,
            rows,
            cols,
        } => {
            ensure!(rows > 0 && cols > 0, "expected a nonempty rectangle");
            let view = views.get_mut(&instance).context("unknown instance")?;
            view.rect = Some(Rect::new(col, row, cols, rows));
            Ok(view.status())
        }
        Command::Unmount { instance } => {
            let view = views.get_mut(&instance).context("unknown instance")?;
            view.rect = None;
            view.compositing.set(None);
            Ok(view.status())
        }
        Command::TryForeignMount { id } => try_foreign_mount(root, id),
        Command::Focus { instance } => {
            views.get(&instance).context("unknown instance")?.focus()?;
            Ok(Value::Null)
        }
        Command::FocusPair { first, second } => {
            views
                .get(&first)
                .context("unknown first instance")?
                .focus()?;
            views
                .get(&second)
                .context("unknown second instance")?
                .focus()?;
            Ok(Value::Null)
        }
        Command::Blur => {
            orzma.blur()?;
            Ok(Value::Null)
        }
        Command::ForwardKeys { handle, keys } => {
            registration(views, &handle)?.set_forward_keys(key_chords(&keys)?)?;
            Ok(Value::Null)
        }
        Command::Navigate {
            instance,
            navigation,
        } => {
            views
                .get(&instance)
                .context("unknown instance")?
                .navigate(navigation)?;
            Ok(Value::Null)
        }
        Command::Emit {
            handle,
            event,
            payload,
        } => {
            registration(views, &handle)?.emit(&event, &payload)?;
            Ok(Value::Null)
        }
        Command::ReadEvents { handle } => {
            Ok(json!(registration(views, &handle)?.read_events::<Value>()))
        }
        Command::ReadFocus { handle } => Ok(registration(views, &handle)?
            .read_focus_changes()
            .into_iter()
            .map(|event| json!({"instance": event.instance, "focused": event.focused}))
            .collect()),
        Command::ReadUrls { handle } => {
            let view = views.get(&handle).context("unknown registration")?;
            let mut urls = view.urls.lock().unwrap();
            Ok(json!(std::mem::take(&mut *urls)))
        }
        Command::ReadKeys => Ok(json!(std::mem::take(keys))),
        Command::Status => Ok(views
            .iter()
            .map(|(name, view)| (name.clone(), view.status()))
            .collect()),
        Command::Quit => {
            views.clear();
            Ok(Value::Null)
        }
    }
}

fn draw(terminal: &mut Terminal<Backend>, orzma: &Orzma, views: &Placements) -> Result<()> {
    terminal.draw(|frame| {
        let area = frame.area();
        frame.render_widget(
            Paragraph::new("orzma SDK fixture"),
            Rect { height: 1, ..area },
        );
        // One collector holds every widget's rectangle until the SDK backend draws the frame.
        let mut placements = orzma.frame();
        for view in views.values() {
            if let Some(rect) = view.rect {
                let compositing = Rc::clone(&view.compositing);
                let widget = WebviewWidget::new(view.id())
                    .on_compositing_change(move |visible| compositing.set(Some(visible)));
                frame.render_stateful_widget(widget, rect, &mut *placements);
            }
        }
    })?;
    Ok(())
}

struct Screen;

impl Screen {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let screen = Self;
        execute!(io::stdout(), EnterAlternateScreen)?;
        Ok(screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
}

fn run(case: &Path) -> Result<()> {
    let orzma = Orzma::connect()?;
    let _screen = Screen::enter()?;
    let mut terminal = Terminal::new(OrzmaBackend::new(
        CrosstermBackend::new(io::stdout()),
        &orzma,
    ))?;
    let mut views = Placements::new();
    draw(&mut terminal, &orzma, &views)?;
    publish(
        case,
        "ready.json",
        &json!({"sdk": "ratatui_orzma", "version": "0.6.1"}),
    )?;

    let root = case.join("ui");
    let request = case.join("command.json");
    let mut last_command = Instant::now();
    let mut keys = Vec::new();
    loop {
        while event::poll(Duration::ZERO)? {
            if let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                keys.push(json!({
                    "key": format!("{:?}", key.code),
                    "modifiers": format!("{:?}", key.modifiers),
                }));
            }
        }
        if let Some(input) = receive(&request)? {
            last_command = Instant::now();
            let action = input["action"]
                .as_str()
                .context("missing action")?
                .to_owned();
            let result = serde_json::from_value(input)
                .map_err(anyhow::Error::new)
                .and_then(|input| command(&orzma, &root, &mut views, &mut keys, input));
            draw(&mut terminal, &orzma, &views)?;
            let reply = match result {
                Ok(data) => json!({"action": action, "ok": true, "data": data}),
                Err(error) => json!({"action": action, "ok": false, "error": format!("{error:#}")}),
            };
            publish(case, "reply.json", &reply)?;
            if action == "quit" {
                return Ok(());
            }
        } else {
            ensure!(
                last_command.elapsed() < Duration::from_secs(120),
                "harness stopped issuing commands"
            );
            draw(&mut terminal, &orzma, &views)?;
            thread::sleep(Duration::from_millis(30));
        }
    }
}

fn main() -> Result<()> {
    let case = match env::args_os().nth(1) {
        Some(path) => std::path::absolute(PathBuf::from(path))?,
        None => env::current_dir()?,
    };
    if let Err(error) = run(&case) {
        let _ = fs::write(case.join("child-error.txt"), format!("{error:#}\n"));
        return Err(error);
    }
    Ok(())
}
