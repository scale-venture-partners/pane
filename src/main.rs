#![forbid(unsafe_code)]

mod agents;
mod app;
mod cli;
mod config;
mod demo;
mod detail;
mod diff;
mod gh;
mod http;
mod judge;
mod judgments;
mod linear;
mod markdown;
mod marks;
mod runner;
mod sessions;
mod stack;
mod textarea;
mod triage;
mod ui;

use anyhow::Result;
use app::{App, Msg};
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use std::io::stdout;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Notify};

#[tokio::main]
async fn main() -> Result<()> {
    let mode = match cli::parse(std::env::args().skip(1)) {
        Ok(m) => m,
        Err(e) => {
            eprintln!(
                "pane: {e}\n\n{}",
                cli::usage(&config::path().display().to_string())
            );
            std::process::exit(2);
        }
    };
    let demo = match mode {
        cli::Cli::Help => {
            println!("{}", cli::usage(&config::path().display().to_string()));
            return Ok(());
        }
        cli::Cli::Version => {
            println!("pane {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        cli::Cli::Check => {
            let cfg = config::load()?;
            let snap = gh::fetch_all(&cfg, |_, _| {}).await?;
            for (kind, i) in snap
                .prs
                .iter()
                .map(|i| ("pr", i))
                .chain(snap.issues.iter().map(|i| ("issue", i)))
            {
                println!("{kind} {}", i.url);
            }
            return Ok(());
        }
        cli::Cli::Run { demo } => demo,
    };
    let cfg = if demo {
        config::Config::default()
    } else {
        config::load()?
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
    let refresh = Arc::new(Notify::new());

    let input_tx = tx.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if input_tx.send(Msg::Term(ev)).is_err() {
                break;
            }
        }
    });

    let tick_tx = tx.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_millis(100));
        loop {
            iv.tick().await;
            if tick_tx.send(Msg::Tick).is_err() {
                break;
            }
        }
    });

    if !demo {
        let (list_tx, list_cfg, notify) = (tx.clone(), cfg.clone(), refresh.clone());
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_secs(list_cfg.refresh_secs));
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = iv.tick() => {}
                    _ = notify.notified() => iv.reset(),
                }
                let _ = list_tx.send(Msg::Loading);
                let progress_tx = list_tx.clone();
                let r = gh::fetch_all(&list_cfg, move |done, total| {
                    let _ = progress_tx.send(Msg::Progress(done, total));
                })
                .await
                .map_err(|e| format!("{e:#}"));
                if list_tx.send(Msg::List(r)).is_err() {
                    break;
                }
                if let Some(linear) = &list_cfg.linear {
                    let r = linear::fetch(linear).await.map_err(|e| format!("{e:#}"));
                    if list_tx.send(Msg::Linear(r)).is_err() {
                        break;
                    }
                }
            }
        });

        let viewer_tx = tx.clone();
        tokio::spawn(async move {
            let r = gh::viewer().await.map_err(|e| format!("{e:#}"));
            let _ = viewer_tx.send(Msg::Viewer(r));
        });
    }

    let sessions_refresh = Arc::new(Notify::new());
    let pinned_shared = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
    if !demo && cfg.import_sessions {
        let (import_tx, import_cfg, import_wake) =
            (tx.clone(), cfg.clone(), sessions_refresh.clone());
        let import_pinned = pinned_shared.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_secs(45));
            loop {
                tokio::select! {
                    _ = iv.tick() => {}
                    _ = import_wake.notified() => tokio::time::sleep(Duration::from_secs(3)).await,
                }
                let c = import_cfg.clone();
                let keep = import_pinned.lock().map(|k| k.clone()).unwrap_or_default();
                let Ok((list, errors)) =
                    tokio::task::spawn_blocking(move || sessions::import(&c, &keep)).await
                else {
                    continue;
                };
                if import_tx.send(Msg::Sessions(list, errors)).is_err() {
                    break;
                }
            }
        });
    }

    let mut app = App::new(cfg, tx, refresh);
    app.sessions_refresh = sessions_refresh;
    app.pinned_shared = pinned_shared;
    if demo {
        app.load_demo();
    } else {
        app.load_agents();
        app.load_layout();
        app.enable_judge()?;
        app.load_renames()?;
        app.load_marks()?;
        app.refresh_titles();
    }
    let mut terminal = ratatui::init();
    let panic_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(stdout(), DisableMouseCapture, DisableBracketedPaste);
        panic_hook(info);
    }));
    execute!(stdout(), EnableMouseCapture, EnableBracketedPaste)?;

    let result = run(&mut terminal, &mut app, &mut rx).await;

    execute!(stdout(), DisableMouseCapture, DisableBracketedPaste)?;
    ratatui::restore();
    result
}

async fn run(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    rx: &mut mpsc::UnboundedReceiver<Msg>,
) -> Result<()> {
    let mut dirty = true;
    loop {
        if dirty {
            // Terminals that support synchronized output show each frame whole; others ignore this.
            execute!(stdout(), BeginSynchronizedUpdate)?;
            let drawn = terminal.draw(|f| ui::draw(f, app));
            execute!(stdout(), EndSynchronizedUpdate)?;
            drawn?;
        }
        let Some(msg) = rx.recv().await else {
            return Ok(());
        };
        dirty = app.update(msg);
        while let Ok(m) = rx.try_recv() {
            dirty |= app.update(m);
        }
        if app.quit {
            return Ok(());
        }
    }
}
