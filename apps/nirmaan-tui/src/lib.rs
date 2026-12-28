//! Terminal frontend. It only renders engine events and answers engine requests.

mod app;
mod commands;
mod text;
mod view;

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
        }
        if app.quit {
            break Ok(());
        }
    };
    app.shutdown().await;
    restore();
    result
}
