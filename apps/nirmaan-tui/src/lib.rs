//! Terminal frontend. It only renders engine events and answers engine requests.

mod app;
mod commands;
mod providers;
mod repo;
mod tasks;
mod text;
mod undo;
mod view;
mod web;

#[cfg(test)]
mod tests;

use std::io::stdout;
use std::time::Duration;

use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use ratatui::crossterm::execute;
use tokio::sync::mpsc::unbounded_channel;

pub use app::{App, Options};

fn restore() {
    let _ = execute!(stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
}

pub async fn run(options: Options) -> anyhow::Result<()> {
    let (event_tx, mut events) = unbounded_channel();
    let (request_tx, mut requests) = unbounded_channel();
    let mut app = App::new(options, event_tx, request_tx)?;

    let mut terminal = ratatui::try_init()?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // A panic on a worker thread ends that task, not the interface.
        if std::thread::current().name() == Some("main") {
            restore();
            hook(info);
        }
    }));
    execute!(stdout(), EnableMouseCapture, EnableBracketedPaste)?;

    let (input_tx, mut input) = unbounded_channel();
    std::thread::spawn(move || {
        while let Ok(event) = event::read() {
            if input_tx.send(event).is_err() {
                break;
            }
        }
    });

    let mut tick = tokio::time::interval(Duration::from_millis(100));
    // Closing the terminal must not leave background processes running.
    let mut hangup = std::pin::pin!(terminated());
    let result = loop {
        if let Err(error) = terminal.draw(|frame| view::draw(frame, &mut app)) {
            break Err(error.into());
        }
        tokio::select! {
            event = input.recv() => match event {
                Some(event) => app.on_terminal(event),
                None => break Ok(()),
            },
            Some(event) = events.recv() => {
                app.apply(event);
                while let Ok(event) = events.try_recv() {
                    app.apply(event);
                }
            }
            Some(request) = requests.recv() => app.on_request(request),
            _ = tick.tick() => app.on_tick(),
            _ = &mut hangup => break Ok(()),
        }
        if app.quit {
            break Ok(());
        }
    };
    app.shutdown().await;
    let stopped = app.processes.kill_all();
    restore();
    if stopped > 0 {
        println!("Stopped {stopped} background process(es).");
    }
    result
}

/// Resolves when the system asks Nirmaan to end.
async fn terminated() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let (Ok(mut term), Ok(mut hup)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) {
            tokio::select! {
                _ = term.recv() => return,
                _ = hup.recv() => return,
            }
        }
    }
    std::future::pending::<()>().await;
}

/// Read a line from the terminal without showing it. `None` means it was
/// abandoned with Ctrl+C or Ctrl+D.
pub fn read_hidden(prompt: &str) -> std::io::Result<Option<String>> {
    use ratatui::crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};
    use std::io::Write;

    let mut err = std::io::stderr();
    write!(err, "{prompt}")?;
    err.flush()?;
    enable_raw_mode()?;
    let mut typed = String::new();
    let outcome = loop {
        let event = match event::read() {
            Ok(event) => event,
            Err(error) => break Err(error),
        };
        let Event::Key(key) = event else { continue };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter => break Ok(Some(typed.clone())),
            KeyCode::Esc => break Ok(None),
            KeyCode::Char('c' | 'd') if control => break Ok(None),
            KeyCode::Char('u') if control => typed.clear(),
            KeyCode::Char(c) if !control => typed.push(c),
            KeyCode::Backspace => {
                typed.pop();
            }
            _ => {}
        }
    };
    disable_raw_mode()?;
    writeln!(err)?;
    outcome
}
