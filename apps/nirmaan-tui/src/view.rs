//! Drawing. Reads state; the only thing written back is where rows landed.

use std::time::{SystemTime, UNIX_EPOCH};

use nirmaan_core::Outcome;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;

use crate::app::{App, Card, Entry, State, Target};
use crate::commands::{Overlay, COMMANDS};
use crate::text::{clean, fit, shimmer, width, wrap};

const PANEL: Color = Color::Indexed(236);
const DETAIL_LINES: usize = 40;

type Row = (Line<'static>, Option<Target>);

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

/// Two aligned columns; long descriptions wrap under their own column.
/// `selected` highlights that entry. Returns the lines and where it starts.
fn table(
    rows: &[(String, String)],
    selected: Option<usize>,
    numbered: bool,
    total: usize,
) -> (Vec<Line<'static>>, usize) {
    let digits = |i: usize| {
        if numbered {
            format!("{}. ", i + 1)
        } else {
            String::new()
        }
    };
    let number = if numbered {
        digits(rows.len()).len()
    } else {
        0
    };
    let widest = rows
        .iter()
        .map(|(l, _)| width(&clean(l)))
        .max()
        .unwrap_or(0);
    let has_help = rows.iter().any(|(_, h)| !h.is_empty());
    let room = total.saturating_sub(2 + number);
    let label = if has_help {
        widest.min(room * 3 / 5)
    } else {
        widest.min(room)
    };
    let help_width = room.saturating_sub(label + 2);
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, (name, help)) in rows.iter().enumerate() {
        let active = selected == Some(i);
        if active {
            start = lines.len();
        }
        let marker = if active { "› " } else { "  " };
        let name = fit(name, label);
        let pad = " ".repeat(label.saturating_sub(width(&name)) + 2);
        let wrapped = if help_width >= 8 {
            wrap(help, help_width)
        } else {
            Vec::new()
        };
        for (n, part) in (0..wrapped.len().max(1)).map(|n| (n, wrapped.get(n))) {
            let left = if n == 0 {
                format!("{marker}{:<number$}{name}{pad}", digits(i))
            } else {
                " ".repeat(2 + number + label + 2)
            };
            let right = part.cloned().unwrap_or_default();
            let fill = " ".repeat(total.saturating_sub(width(&left) + width(&right)));
            lines.push(if active {
                Line::styled(
                    format!("{left}{right}{fill}"),
                    Style::new().bg(Color::Cyan).fg(Color::Black),
                )
            } else {
                Line::from(vec![Span::raw(left), Span::styled(right, dim())])
            });
        }
    }
    (lines, start)
}

fn welcome(app: &App, total: usize, rows: &mut Vec<Row>) {
    let banner: &[&str] = if total >= 34 {
        &[
            "█▄ █ █ █▀█ █▀▄▀█ ▄▀█ ▄▀█ █▄ █",
            "█ ▀█ █ █▀▄ █ ▀ █ █▀█ █▀█ █ ▀█",
        ]
    } else {
        &["N I R M A A N"]
    };
    rows.push((Line::default(), None));
    for line in banner {
        rows.push((
            Line::styled(format!("  {line}"), bold().fg(Color::Cyan)),
            None,
        ));
    }
    rows.push((Line::default(), None));
    if app.workspace.is_none() {
        let text =
            "No active workspace: chat only. Start Nirmaan inside a project, or use /workspace.";
        for line in wrap(text, total.saturating_sub(2)) {
            rows.push((
                Line::styled(format!("  {line}"), Style::new().fg(Color::Yellow)),
                None,
            ));
        }
        rows.push((Line::default(), None));
    }
    let mut suggested = vec![("COMMAND".to_string(), "DESCRIPTION".to_string())];
    for name in [
        "/help",
        "/sessions",
        "/model",
        "/mode",
        "/agent-config",
        "/permissions",
    ] {
        if let Some((n, about)) = COMMANDS.iter().find(|(n, _)| *n == name) {
            suggested.push((n.to_string(), about.to_string()));
        }
    }
    let (lines, _) = table(&suggested, None, false, total);
    rows.extend(lines.into_iter().map(|l| (l, None)));
}

fn card_rows(app: &App, index: usize, card: &Card, total: usize, rows: &mut Vec<Row>) {
    let running = card.outcome.is_none();
    let moving = !app.config.reduced_motion;
    let arrow = if card.expanded { "▾" } else { "▸" };
    let seconds = card
        .elapsed
        .or_else(|| running.then(|| card.started.elapsed()))
        .map(|d| d.as_secs());
    let time = seconds.map_or(String::new(), |s| {
        format!(" for {s} second{}", if s == 1 { "" } else { "s" })
    });
    let title = match card.outcome {
        None => format!("Working{time}…"),
        Some(Outcome::Completed) => format!("Worked{time}"),
        Some(Outcome::Cancelled) => format!("Interrupted{}", time.replace(" for", " after")),
        Some(Outcome::Stalled) => format!("Stalled{}", time.replace(" for", " after")),
        Some(Outcome::LimitReached) => {
            format!("Stopped at a limit{}", time.replace(" for", " after"))
        }
        Some(Outcome::Failed) => format!("Failed{}", time.replace(" for", " after")),
    };
    let target = (index, None);
    let mut spans = vec![Span::raw(format!("{arrow} "))];
    // The header shimmers only while it is the sole sign of activity.
    if running && !card.expanded {
        spans.extend(shimmer(
            &fit(&title, total.saturating_sub(2)),
            app.tick,
            moving,
        ));
    } else {
        spans.push(Span::styled(fit(&title, total.saturating_sub(2)), bold()));
    }
    let mut header = Line::from(spans);
    if app.focus == Some(target) {
        header = header.style(Style::new().bg(PANEL));
    }
    rows.push((header, Some(target)));
    if !card.expanded {
        return;
    }
    for (i, item) in card.items.iter().enumerate() {
        let target = (index, Some(i));
        let (mark, color) = match item.state {
            State::Active => ("◉", Color::Cyan),
            State::Done => ("✓", Color::Green),
            State::Failed => ("✗", Color::Red),
            State::Note => ("·", Color::DarkGray),
        };
        let label = match &item.agent {
            // Running: what it is doing now. Finished: how much it did.
            Some(agent) => {
                let tail = match (item.state, agent.actions.last()) {
                    (State::Active, Some(last)) => format!(" · {last}"),
                    (State::Active, None) => String::new(),
                    _ => format!(" · {}", agent.count()),
                };
                // Keep the progress visible when the task is long.
                let room = total.saturating_sub(4);
                let head = fit(
                    &item.label,
                    room.saturating_sub(tail.chars().count().min(room / 2)),
                );
                fit(&format!("{head}{tail}"), room)
            }
            None => fit(&item.label, total.saturating_sub(4)),
        };
        let mut spans = vec![Span::styled(format!("  {mark} "), Style::new().fg(color))];
        if item.state == State::Active {
            spans.extend(shimmer(&label, app.tick, moving));
        } else {
            spans.push(Span::raw(label));
        }
        let mut line = Line::from(spans);
        if app.focus == Some(target) {
            line = line.style(Style::new().bg(PANEL));
        }
        rows.push((line, Some(target)));
        if item.open {
            let lines = wrap(item.detail.trim_end(), total.saturating_sub(6));
            for text in lines.iter().take(DETAIL_LINES) {
                let color = match text.chars().next() {
                    Some('+') if item.diff => Color::Green,
                    Some('-') if item.diff => Color::Red,
                    _ => Color::DarkGray,
                };
                rows.push((
                    Line::styled(format!("    │ {text}"), Style::new().fg(color)),
                    Some(target),
                ));
            }
            if lines.len() > DETAIL_LINES {
                let more = lines.len() - DETAIL_LINES;
                rows.push((
                    Line::styled(
                        format!("    │ … {more} more lines (/export has all)"),
                        dim(),
                    ),
                    Some(target),
                ));
            }
        }
    }
    if running && !card.items.iter().any(|i| i.state == State::Active) {
        let mut spans = vec![Span::styled("  ◉ ", Style::new().fg(Color::Cyan))];
        spans.extend(shimmer("Waiting for the model", app.tick, moving));
        rows.push((Line::from(spans), None));
    }
}

fn diff_rows(title: &str, text: &str, total: usize, rows: &mut Vec<Row>) {
    const MOST: usize = 400;
    rows.push((Line::default(), None));
    rows.push((Line::styled(fit(title, total), bold()), None));
    let lines = wrap(text.trim_end(), total);
    let hidden = lines.len().saturating_sub(MOST);
    for line in lines.into_iter().take(MOST) {
        let style = if line.starts_with("diff --git") {
            bold()
        } else if line.starts_with("+++") || line.starts_with("---") {
            dim()
        } else if line.starts_with('+') {
            Style::new().fg(Color::Green)
        } else if line.starts_with('-') {
            Style::new().fg(Color::Red)
        } else if line.starts_with("@@") {
            Style::new().fg(Color::Cyan)
        } else {
            dim()
        };
        rows.push((Line::styled(line, style), None));
    }
    if hidden > 0 {
        rows.push((Line::styled(format!("… {hidden} more lines"), dim()), None));
    }
}

fn transcript(app: &App, total: usize) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    if app.entries.is_empty() {
        welcome(app, total, &mut rows);
        return rows;
    }
    for (index, entry) in app.entries.iter().enumerate() {
        match entry {
            Entry::User(text) => {
                rows.push((Line::default(), None));
                for (n, line) in wrap(text, total.saturating_sub(2)).into_iter().enumerate() {
                    let marker = if n == 0 { "› " } else { "  " };
                    rows.push((Line::styled(format!("{marker}{line}"), bold()), None));
                }
            }
            Entry::Assistant(text) => {
                rows.push((Line::default(), None));
                rows.extend(wrap(text, total).into_iter().map(|l| (Line::raw(l), None)));
            }
            Entry::Notice(text) => {
                for line in wrap(text, total) {
                    rows.push((Line::styled(line, dim()), None));
                }
            }
            Entry::Card(card) => card_rows(app, index, card, total, &mut rows),
            Entry::Diff { title, text } => diff_rows(title, text, total, &mut rows),
        }
    }
    if app.running.is_some() && !app.live.is_empty() {
        rows.push((Line::default(), None));
        rows.extend(
            wrap(&app.live, total)
                .into_iter()
                .map(|l| (Line::raw(l), None)),
        );
    }
    rows
}

/// The bottom panel for whichever overlay is on top.
fn overlay_lines(
    app: &App,
    overlay: &Overlay,
    total: usize,
    height: usize,
) -> (Vec<Line<'static>>, usize) {
    let heading = |text: &str| -> Vec<Line<'static>> {
        let mut lines: Vec<Line> = wrap(text, total)
            .into_iter()
            .map(|l| Line::styled(l, bold()))
            .collect();
        lines.push(Line::default());
        lines
    };
    let footer = |text: &str| Line::styled(fit(text, total), dim());
    let (mut lines, body, start, hint) = match overlay {
        Overlay::Menu(menu) => {
            let rows: Vec<(String, String)> = menu
                .visible()
                .iter()
                .map(|(l, h, _)| (l.clone(), h.clone()))
                .collect();
            let (body, start) = table(&rows, Some(menu.selected), true, total);
            // A question may be followed by the details it is about.
            let (question, details) = menu.title.split_once('\n').unwrap_or((&menu.title, ""));
            let mut head = heading(question);
            if !details.is_empty() {
                head.pop();
                head.extend(wrap(details, total).into_iter().map(Line::raw));
                head.push(Line::default());
            }
            if !menu.filter.is_empty() {
                head.push(Line::styled(format!("filter: {}", menu.filter), dim()));
            }
            (
                head,
                body,
                start,
                "enter select · esc back · type to filter",
            )
        }
        Overlay::Prompt(p) => {
            let shown = if p.secret() {
                "•".repeat(p.value.chars().count())
            } else {
                p.value.clone()
            };
            let body = wrap(&format!("› {shown}▏"), total)
                .into_iter()
                .map(Line::raw)
                .collect();
            (heading(&p.title), body, 0, "enter confirm · esc cancel")
        }
        Overlay::Approval(ask) => {
            let rows: Vec<(String, String)> = ask
                .choices
                .iter()
                .map(|(l, _)| (l.to_string(), String::new()))
                .collect();
            let (body, start) = table(&rows, Some(ask.selected), true, total);
            // A small screen gives up the heading and gaps before the text.
            let roomy = height >= body.len() + 10;
            let mut head = if roomy {
                heading("Permission needed")
            } else {
                Vec::new()
            };
            // The whole command must be readable before it is approved, so a
            // long one is scrolled, from its start.
            let text = wrap(&nirmaan_core::for_approval(&ask.action), total);
            let around = head.len() + body.len() + if roomy { 3 } else { 2 };
            let room = height.saturating_sub(around);
            if text.len() <= room {
                ask.scroll.set(0);
                ask.page.set(0);
                head.extend(text.into_iter().map(Line::raw));
            } else {
                let page = room.saturating_sub(1).max(1);
                let scroll = ask.scroll.get().min(text.len().saturating_sub(page));
                ask.scroll.set(scroll);
                ask.page.set(page);
                let below = text.len() - (scroll + page).min(text.len());
                head.extend(text.into_iter().skip(scroll).take(page).map(Line::raw));
                let marker = match below {
                    0 => "▲ end of the request · PgUp to go back".to_string(),
                    1 => "▼ 1 more line · PgDn to read it".to_string(),
                    more => format!("▼ {more} more lines · PgDn to read them"),
                };
                let style = Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);
                head.push(Line::styled(fit(&marker, total), style));
            }
            if roomy {
                head.push(Line::default());
            }
            let hint = match ask.choices.len() {
                2 => "y allow · n or esc deny · asked every time",
                _ => "y once · a session · n or esc deny",
            };
            (head, body, start, hint)
        }
        Overlay::Question(ask) => {
            let rows: Vec<(String, String)> = ask
                .question
                .options
                .iter()
                .zip(&ask.checked)
                .map(|(o, checked)| {
                    let mark = match (ask.question.multiple, checked) {
                        (false, _) => "",
                        (true, true) => "[x] ",
                        (true, false) => "[ ] ",
                    };
                    (format!("{mark}{o}"), String::new())
                })
                .collect();
            let (mut body, start) = table(&rows, Some(ask.selected), true, total);
            body.push(Line::raw(format!("Your answer: {}▏", clean(&ask.typed))));
            let hint = if ask.question.multiple {
                "space toggle · enter send · esc skip"
            } else {
                "choose or type · enter send · esc skip"
            };
            (heading(&ask.question.text), body, start, hint)
        }
    };
    let _ = app;
    let start = start + lines.len();
    lines.extend(body);
    // The permission dialog has measured itself to the line.
    if !matches!(overlay, Overlay::Approval(_)) || height > lines.len() + 1 {
        lines.push(Line::default());
    }
    lines.push(footer(hint));
    (lines, start)
}

/// The window of `lines` that keeps line `start` visible.
fn window(lines: Vec<Line<'static>>, start: usize, height: usize) -> Vec<Line<'static>> {
    let skip = (start + 3)
        .saturating_sub(height)
        .min(lines.len().saturating_sub(height));
    lines.into_iter().skip(skip).take(height).collect()
}

fn status(app: &App, total: usize) -> Vec<Line<'static>> {
    let model = app.config.active().map(|(_, m)| m.clone()).ok();
    let thinking = match &model {
        Some(m) if !m.thinking.levels().is_empty() => {
            m.level.clone().unwrap_or_else(|| "default".into())
        }
        _ => "n/a".into(),
    };
    let mut directory = app
        .workspace
        .as_ref()
        .map_or("no workspace".to_string(), |w| {
            w.root().display().to_string()
        });
    if let Some(home) = std::env::var_os("HOME") {
        let home = home.to_string_lossy();
        if let Some(rest) = directory
            .strip_prefix(home.as_ref())
            .filter(|_| home.len() > 1)
        {
            directory = format!("~{rest}");
        }
    }
    let queued = app.follow_ups.lock().expect("queue").len();
    let state = match (&app.running, app.overlays.last()) {
        (_, Some(Overlay::Approval(..) | Overlay::Question(..))) => "waiting for you",
        (Some(_), _) => "working · esc interrupts",
        _ => "ready",
    };
    let mode = app.config.mode.label();
    let profile = app.config.permissions.label();
    let name = model.map_or(app.config.model.clone(), |m| m.id);
    // A command such as /review only reads, whatever mode is chosen.
    let mode = match &app.running {
        Some(running) if running.read_only => "Mode: plan, for this command".into(),
        _ => format!("Mode: {mode} ({profile})"),
    };
    let mut parts = vec![
        mode,
        format!("Model: {name}"),
        format!("Thinking: {thinking}"),
        format!("Directory: {directory}"),
        state.to_string(),
    ];
    if queued > 0 {
        parts.push(format!("{queued} queued"));
    }
    let background = app.processes.running().len();
    if background > 0 {
        parts.push(format!("Processes: {background}"));
    }
    // Beside the model, as it is that model's window.
    match app.usage {
        Some((tokens, window)) if window > 0 => {
            parts.insert(3, format!("Context: {}%", tokens * 100 / window))
        }
        Some((tokens, _)) => parts.insert(3, format!("Context: ~{}k", tokens / 1000)),
        None => {}
    }
    // Pack as many fields per line as fit.
    let mut lines: Vec<String> = Vec::new();
    for part in parts {
        match lines.last_mut() {
            Some(line) if width(line) + width(&part) + 3 <= total => {
                line.push_str(" · ");
                line.push_str(&part);
            }
            _ => lines.push(fit(&part, total)),
        }
    }
    lines.into_iter().map(|l| Line::styled(l, dim())).collect()
}

fn age(then: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    match (now - then).max(0) {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

fn sidebar(frame: &mut Frame, app: &App, area: Rect) {
    let Some(sidebar) = &app.sidebar else { return };
    let total = area.width.saturating_sub(2) as usize;
    let mut lines = vec![
        Line::styled("Sessions", bold()),
        Line::styled(fit(&format!("search: {}▏", sidebar.search), total), dim()),
    ];
    let mut start = 0;
    for (i, s) in sidebar.sessions.iter().enumerate() {
        let active = i == sidebar.selected;
        if active {
            start = lines.len();
        }
        let style = if active {
            Style::new().bg(Color::Cyan).fg(Color::Black)
        } else {
            Style::new()
        };
        let here = if app.current_session() == Some(s.id.as_str()) {
            "• "
        } else {
            "  "
        };
        let title = Line::styled(fit(&format!("{here}{}", s.title), total), style);
        lines.push(fill(title, total as u16));
        let project = s
            .workspace
            .as_deref()
            .and_then(|w| w.rsplit(['/', '\\']).next())
            .unwrap_or("chat");
        lines.push(Line::styled(
            fit(&format!("    {} · {project}", age(s.updated_at)), total),
            dim(),
        ));
    }
    if sidebar.sessions.is_empty() {
        lines.push(Line::styled("  none yet", dim()));
    }
    let height = area.height.saturating_sub(2) as usize;
    let mut lines = window(lines, start, height);
    lines.push(Line::styled(fit("enter open · del delete", total), dim()));
    lines.push(Line::styled(fit("^r rename · ^n new · esc", total), dim()));
    frame.render_widget(
        Paragraph::new(lines).block(Block::new().style(Style::new().bg(PANEL))),
        area,
    );
}

/// A line's background covers only its text, so pad a shaded row to the edge.
fn fill(mut line: Line<'_>, width: u16) -> Line<'_> {
    if line.style.bg.is_some() {
        let missing = (width as usize).saturating_sub(line.width());
        if missing > 0 {
            line.spans.push(Span::raw(" ".repeat(missing)));
        }
    }
    line
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let mut area = frame.area();
    if area.width < 10 || area.height < 6 {
        frame.render_widget(Paragraph::new("Enlarge the terminal"), area);
        return;
    }
    if app.sidebar.is_some() {
        // The chat stays visible beside it, however narrow the screen.
        let side = 34.min(area.width * 3 / 5);
        let [left, rest] =
            Layout::horizontal([Constraint::Length(side), Constraint::Min(1)]).areas(area);
        sidebar(frame, app, left);
        area = rest;
    }
    let total = area.width as usize;
    let inner = total.saturating_sub(2);
    let status = status(app, total);

    // Bottom section: either an overlay panel, or popup + queue + input.
    let mut bottom: Vec<Line> = Vec::new();
    let mut cursor = None;
    if let Some(overlay) = app.overlays.last() {
        let height = (area.height as usize).saturating_sub(status.len() + 2);
        let (lines, start) = overlay_lines(app, overlay, inner, height);
        let panel = Style::new().bg(PANEL);
        bottom = window(lines, start, height)
            .into_iter()
            .map(|l| {
                let style = panel.patch(l.style);
                let mut spans = vec![Span::raw(" ")];
                spans.extend(l.spans);
                Line::from(spans).style(style)
            })
            .collect();
    } else {
        let matches = app.slash_matches();
        if !matches.is_empty() {
            let rows: Vec<(String, String)> = matches
                .iter()
                .map(|(n, a)| (n.to_string(), a.to_string()))
                .collect();
            let selected = app.slash_selected.min(rows.len() - 1);
            let (lines, start) = table(&rows, Some(selected), false, total);
            bottom.extend(window(lines, start, 8.min(area.height as usize / 2)));
        }
        for queued in app.follow_ups.lock().expect("queue").iter().take(3) {
            bottom.push(Line::styled(fit(&format!("  ⋯ {queued}"), total), dim()));
        }
        // Lay the input out by hand so the cursor position is exact.
        let mut lines = vec![String::new()];
        let mut used = 0;
        let mut at = (0, 0);
        for (i, c) in app.input.iter().enumerate() {
            let w = width(&c.to_string());
            if *c != '\n' && used + w > inner.saturating_sub(1) {
                lines.push(String::new());
                used = 0;
            }
            if i == app.cursor {
                at = (lines.len() - 1, used);
            }
            if *c == '\n' {
                lines.push(String::new());
                used = 0;
            } else {
                lines
                    .last_mut()
                    .expect("line")
                    .push_str(&clean(&c.to_string()));
                used += w;
            }
        }
        if app.cursor == app.input.len() {
            at = (lines.len() - 1, used);
        }
        let shown = lines.len().min(5);
        let skip = (at.0 + 1).saturating_sub(shown);
        let panel = Style::new().bg(PANEL);
        bottom.push(Line::styled(" ", panel));
        cursor = Some((at.0 - skip + bottom.len(), at.1 + 2));
        for (n, line) in lines.into_iter().enumerate().skip(skip).take(shown) {
            let marker = if n == 0 { "› " } else { "  " };
            let mut spans = vec![Span::styled(marker, bold()), Span::raw(line)];
            if app.input.is_empty() {
                let hint = if app.running.is_some() {
                    "Add a follow-up…"
                } else {
                    "Ask anything, or / for commands"
                };
                spans.push(Span::styled(fit(hint, inner.saturating_sub(2)), dim()));
            }
            bottom.push(Line::from(spans).style(panel));
        }
        bottom.push(Line::styled(" ", panel));
    }

    let height = (bottom.len() as u16).min(area.height.saturating_sub(status.len() as u16 + 1));
    let [main, lower, foot] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(height),
        Constraint::Length(status.len() as u16),
    ])
    .areas(area);

    let rows = transcript(app, total);
    let visible = main.height as usize;
    let max_scroll = rows.len().saturating_sub(visible);
    app.scroll = app.scroll.min(max_scroll);
    if let Some(focus) = app.focus {
        // Keep the focused line on screen.
        if let Some(line) = rows.iter().position(|(_, t)| *t == Some(focus)) {
            let top = max_scroll - app.scroll;
            if line < top {
                app.scroll = max_scroll - line.min(max_scroll);
            } else if line >= top + visible {
                app.scroll = max_scroll - (line + 1 - visible).min(max_scroll);
            }
        }
    }
    // The welcome screen reads from the top.
    let top = if app.entries.is_empty() {
        0
    } else {
        max_scroll - app.scroll
    };
    app.rows.clear();
    let shown: Vec<Line> = rows
        .into_iter()
        .skip(top)
        .take(visible)
        .enumerate()
        .map(|(n, (line, target))| {
            if let Some(target) = target {
                app.rows.push((main.y + n as u16, target));
            }
            fill(line, main.width)
        })
        .collect();
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(shown), main);
    let bottom: Vec<Line> = bottom.into_iter().map(|l| fill(l, lower.width)).collect();
    frame.render_widget(Paragraph::new(bottom), lower);
    frame.render_widget(Paragraph::new(status), foot);
    if let (Some((row, column)), None) = (cursor, &app.sidebar) {
        if (row as u16) < lower.height {
            frame.set_cursor_position((lower.x + column as u16, lower.y + row as u16));
        }
    }
}
