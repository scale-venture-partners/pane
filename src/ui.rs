use crate::agents::{self, Agent, State};
use crate::app::{nav, App, Mode, Pane, Tab};
use crate::detail::{self, state_mark, DetailView};
use crate::gh::{Ci, Item, Kind, Label};
use chrono::Utc;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Scrollbar,
    ScrollbarOrientation, ScrollbarState, Wrap,
};
use ratatui::Frame;

pub(crate) const DIM: Color = Color::Indexed(245);
const SEL_BG: Color = Color::Indexed(238);
/// From this terminal width all four columns are drawn.
const ALL_COLUMNS_MIN: u16 = 150;
/// From here to `ALL_COLUMNS_MIN` the focused column and the details are drawn; below it only
/// the focused column.
const PAIR_MIN: u16 = 90;
const LABEL_MAX: usize = 16;
/// CodeRabbit's orange.
pub(crate) const RABBIT: Color = Color::Indexed(208);

pub fn age(item_time: chrono::DateTime<Utc>, now: chrono::DateTime<Utc>) -> String {
    let secs = (now - item_time).num_seconds().max(0);
    match secs {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", secs / 60),
        3600..=172_799 => format!("{}h", secs / 3600),
        _ if secs < 86_400 * 100 => format!("{}d", secs / 86_400),
        _ => format!("{}mo", secs / (86_400 * 30)),
    }
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub(crate) fn ci_span(ci: Ci) -> Span<'static> {
    match ci {
        Ci::Success => Span::styled("●", Color::Green),
        Ci::Failure => Span::styled("●", Color::Red),
        Ci::Pending => Span::styled("●", Color::Yellow),
        Ci::None => Span::styled("·", DIM),
    }
}

fn review_span(i: &Item) -> Span<'static> {
    if i.draft {
        return Span::styled("◇", DIM);
    }
    match i.review.as_deref() {
        Some("APPROVED") => Span::styled("✓", Color::Green),
        Some("CHANGES_REQUESTED") => Span::styled("✗", Color::Red),
        Some("REVIEW_REQUIRED") => Span::styled("○", Color::Yellow),
        _ => Span::raw(" "),
    }
}

pub(crate) fn gone_color(state: &str) -> Color {
    match state {
        "MERGED" => Color::Magenta,
        "CLOSED" => Color::Red,
        _ => Color::Yellow,
    }
}

fn truecolor() -> bool {
    static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHE.get_or_init(|| {
        matches!(
            std::env::var("COLORTERM").as_deref(),
            Ok("truecolor") | Ok("24bit")
        )
    })
}

/// Nearest entry in the xterm 6x6x6 color cube.
pub fn nearest_256(r: u8, g: u8, b: u8) -> u8 {
    let level = |c: u8| ((c as u16 * 5 + 127) / 255) as u8;
    16 + 36 * level(r) + 6 * level(g) + level(b)
}

pub(crate) fn rgb_color((r, g, b): (u8, u8, u8)) -> Color {
    if truecolor() {
        Color::Rgb(r, g, b)
    } else {
        Color::Indexed(nearest_256(r, g, b))
    }
}

/// Black or white text, whichever is more readable on the label color.
pub fn label_fg((r, g, b): (u8, u8, u8)) -> Color {
    let lum = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
    if lum > 140.0 {
        Color::Black
    } else {
        Color::White
    }
}

fn chip_text(l: &Label, max: usize) -> String {
    format!(" {} ", truncate(&l.name, max))
}

pub(crate) fn chip(l: &Label, max: usize) -> Span<'static> {
    Span::styled(
        chip_text(l, max),
        Style::new().fg(label_fg(l.rgb)).bg(rgb_color(l.rgb)),
    )
}

/// Chips that fit in `budget` columns, plus how many were left out.
fn fit_chips(labels: &[Label], budget: usize) -> (Vec<Span<'static>>, usize) {
    let mut out = vec![];
    let mut used = 0;
    for (n, l) in labels.iter().enumerate() {
        let w = chip_text(l, LABEL_MAX).chars().count() + 1;
        let more = labels.len() - n - 1;
        let reserve = if more > 0 { 4 } else { 0 };
        if used + w + reserve > budget {
            return (out, labels.len() - n);
        }
        out.push(chip(l, LABEL_MAX));
        out.push(Span::raw(" "));
        used += w;
    }
    (out, 0)
}

fn item_line(
    i: &Item,
    fresh: bool,
    width: usize,
    show_author: bool,
    busy: Option<(&'static str, Color)>,
    prefix: &str,
) -> Line<'static> {
    let mut spans = vec![if let Some((glyph, color)) = busy {
        Span::styled(glyph, color)
    } else if fresh {
        Span::styled("◆", Color::Magenta)
    } else {
        Span::raw(" ")
    }];
    if let Some(state) = &i.gone {
        spans.push(Span::styled(format!("{state} "), gone_color(state)));
    } else if i.kind == Kind::Pr {
        spans.push(ci_span(i.ci));
        spans.push(Span::raw(" "));
        spans.push(review_span(i));
        spans.push(Span::raw(" "));
    }
    if !prefix.is_empty() {
        spans.push(Span::styled(prefix.to_string(), DIM));
    }
    let label = i.ref_label();
    let num = format!("{label:<w$}", w = label.chars().count().max(5) + 1);
    let right = if show_author {
        format!("  {} · {:>4}", i.author, age(i.updated_at, Utc::now()))
    } else {
        format!("  {:>4}", age(i.updated_at, Utc::now()))
    };
    let rabbit = i
        .rabbit
        .filter(|r| r.unresolved > 0)
        .map(|r| format!(" CR {}{} ", r.unresolved, if r.capped { "+" } else { "" }));
    let comments = (i.kind == Kind::Issue && i.comments > 0).then(|| {
        if i.comments > 99 {
            "✎ 99+".to_string()
        } else {
            format!("✎ {}", i.comments)
        }
    });
    let comments_w = comments.as_ref().map_or(0, |t| t.chars().count() + 1);
    let rabbit_w = rabbit.as_ref().map_or(0, |t| t.chars().count() + 1);
    let used: usize = spans
        .iter()
        .map(|s| s.content.chars().count())
        .sum::<usize>()
        + num.chars().count()
        + right.chars().count()
        + rabbit_w
        + comments_w;
    let avail = width.saturating_sub(used + 1);
    let budget = if width >= 70 { (avail / 3).min(40) } else { 0 };
    let (mut chips, hidden) = fit_chips(&i.labels, budget);
    if hidden > 0 {
        chips.push(Span::styled(format!("+{hidden}"), DIM));
    }
    let chips_w: usize = chips.iter().map(|c| c.content.chars().count()).sum();
    let title_room = avail.saturating_sub(chips_w);
    let title = truncate(&i.title, title_room);
    let pad = width.saturating_sub(used + title.chars().count() + chips_w);
    spans.push(Span::styled(num, Color::Blue));
    let title_style = if i.draft || i.gone.is_some() {
        Style::new().fg(DIM).italic()
    } else {
        Style::new()
    };
    spans.push(Span::styled(title, title_style));
    if !chips.is_empty() {
        spans.push(Span::raw(" "));
    }
    spans.extend(chips);
    spans.push(Span::raw(
        " ".repeat(pad.saturating_sub(usize::from(chips_w > 0))),
    ));
    if let Some(text) = comments {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(text, Color::Cyan));
    }
    if let Some(text) = rabbit {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(text, Style::new().fg(Color::Black).bg(RABBIT)));
    }
    spans.push(Span::styled(right, DIM));
    Line::from(spans)
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(area);
    app.body_area = body;
    app.all_columns = area.width >= ALL_COLUMNS_MIN;
    app.agent_area = Rect::default();
    app.detail_area = Rect::default();
    app.divs = [Rect::default(); 3];
    for l in &mut app.lists {
        l.area = Rect::default();
    }
    draw_header(f, app, header);

    let first_load = app.last_ok.is_none() && app.prs.is_empty() && app.issues.is_empty();
    if first_load {
        draw_items(f, app, body, Tab::Prs);
    } else if app.all_columns {
        let total = body.width;
        let mut widths = [0u16; 4];
        let mut used = 0;
        for (i, w) in widths.iter_mut().enumerate().take(3) {
            *w = (total * app.weights[i] / 100).max(14);
            used += *w;
        }
        widths[3] = total.saturating_sub(used).max(14);
        let cols = Layout::horizontal(widths.map(Constraint::Length)).split(body);
        for (i, d) in app.divs.iter_mut().enumerate() {
            *d = Rect {
                x: cols[i].right().saturating_sub(1),
                width: 2,
                ..cols[i]
            };
        }
        for (i, pane) in nav::ORDER.into_iter().enumerate() {
            draw_pane(f, app, cols[i], pane);
        }
    } else if area.width >= PAIR_MIN {
        let shown = app.subject_pane();
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)])
                .areas(body);
        draw_pane(f, app, left, shown);
        draw_pane(f, app, right, Pane::Detail);
    } else {
        let shown = app.pane;
        draw_pane(f, app, body, shown);
    }
    draw_footer(f, app, footer);
    if matches!(app.mode, Mode::Help) {
        draw_help(f, area);
    }
    if matches!(app.mode, Mode::Compose(_)) {
        draw_compose(f, app, area);
    }
    if matches!(app.mode, Mode::Goto(_)) {
        draw_goto(f, app, area);
    }
}

fn draw_pane(f: &mut Frame, app: &mut App, area: Rect, pane: Pane) {
    match pane {
        Pane::Issues => draw_items(f, app, area, Tab::Issues),
        Pane::Prs => draw_items(f, app, area, Tab::Prs),
        Pane::Agents => draw_agents(f, app, area),
        Pane::Detail => draw_detail(f, app, area),
    }
}

/// The border of a column: bright with focus, normal when it shows something linked to the
/// selection, dim otherwise.
fn column_border(app: &App, pane: Pane) -> Color {
    if app.pane == pane {
        Color::Yellow
    } else {
        DIM
    }
}

/// How the selected row of a column looks: strong when it has focus, plain when it is the row
/// linked to what is selected elsewhere, none when nothing in the column is linked.
fn selection_style(app: &App, pane: Pane) -> Style {
    let col = match pane {
        Pane::Issues => 0,
        Pane::Agents => 1,
        _ => 2,
    };
    if app.pane == pane || (app.pane == Pane::Detail && app.last_list == pane) {
        Style::new().bg(SEL_BG).bold()
    } else if app.aligned[col] {
        Style::new().bg(SEL_BG)
    } else {
        Style::new()
    }
}

/// Rows linked to the selection get a faint background so a whole chain reads across columns.
const LINK_BG: Color = Color::Indexed(235);

/// The prompt editor: a centered window with the backend chips, the wrapped text and key hints.
fn draw_compose(f: &mut Frame, app: &mut App, area: Rect) {
    let Mode::Compose(c) = &mut app.mode else {
        return;
    };
    let w = area.width.saturating_sub(4).clamp(30, 110);
    let h = (area.height * 7 / 10).clamp(10, area.height.saturating_sub(2).max(10));
    let h = h.min(area.height);
    let w = w.min(area.width);
    let r = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    };
    f.render_widget(Clear, r);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Color::Yellow)
        .title(Line::styled(
            format!(" {} ", c.title),
            Style::new().bold().fg(Color::Yellow),
        ));
    let inner = block.inner(r);
    f.render_widget(block, r);
    if inner.height < 4 || inner.width < 10 {
        return;
    }

    let mut chips: Vec<(Rect, usize)> = vec![];
    let mut spans = vec![Span::styled(" agents ", DIM)];
    let mut x = inner.x + 8;
    for (i, name) in c.backends.iter().enumerate() {
        let on = c.chosen[i];
        let text = format!(" {} {name} ", if on { "[x]" } else { "[ ]" });
        let wd = text.chars().count() as u16;
        chips.push((
            Rect {
                x,
                y: inner.y,
                width: wd,
                height: 1,
            },
            i,
        ));
        spans.push(Span::styled(
            text,
            if on {
                Style::new().bold().fg(Color::Black).bg(Color::Yellow)
            } else {
                Style::new().fg(DIM)
            },
        ));
        spans.push(Span::raw(" "));
        x += wd + 1;
    }
    if c.target == crate::app::Target::New && c.backends.len() > 1 {
        spans.push(Span::styled(" tab cycles · click toggles", DIM));
    }
    f.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect { height: 1, ..inner },
    );
    // The message being answered, so the reply is written with it in view.
    let mut top = inner.y + 2;
    if let Some((who, text)) = c.quote.as_ref().filter(|_| inner.height >= 16) {
        let qw = inner.width.saturating_sub(4) as usize;
        let mut lines = crate::markdown::render(text, qw);
        let keep = 7.min(inner.height as usize / 3);
        let cut = lines.len().saturating_sub(keep);
        lines.drain(..cut);
        let mut shown = vec![Line::styled(
            format!(
                "{who} said{}",
                if cut > 0 { " (the end of it):" } else { ":" }
            ),
            Style::new().bold().fg(Color::Magenta),
        )];
        shown.extend(lines.into_iter().map(|l| {
            let mut spans = vec![Span::styled("▎ ", Color::Magenta)];
            spans.extend(l.spans);
            Line::from(spans)
        }));
        let h = shown.len() as u16;
        f.render_widget(
            Paragraph::new(shown),
            Rect {
                x: inner.x + 1,
                y: top,
                width: inner.width.saturating_sub(2),
                height: h,
            },
        );
        top += h + 1;
        f.render_widget(
            Paragraph::new(Line::styled("─".repeat(inner.width as usize), DIM)),
            Rect {
                y: top - 1,
                height: 1,
                ..inner
            },
        );
    }
    let text_area = Rect {
        x: inner.x + 1,
        y: top,
        width: inner.width.saturating_sub(2),
        height: (inner.y + inner.height).saturating_sub(top + 2),
    };
    c.area
        .fit(text_area.width as usize, text_area.height as usize);
    let chars: Vec<char> = c.area.text().chars().collect();
    let rows = c.area.rows(text_area.width as usize);
    let lines: Vec<Line> = rows
        .iter()
        .skip(c.area.scroll)
        .take(text_area.height as usize)
        .map(|r| Line::raw(chars[r.clone()].iter().collect::<String>()))
        .collect();
    if chars.is_empty() {
        f.render_widget(
            Paragraph::new("Describe the task. Paste as much as you like.")
                .style(Style::new().fg(DIM).italic()),
            text_area,
        );
    } else {
        f.render_widget(Paragraph::new(lines), text_area);
    }
    let (row, col) = c.area.cursor_pos(text_area.width as usize);
    if row >= c.area.scroll && row - c.area.scroll < text_area.height as usize {
        f.set_cursor_position((
            text_area.x + col as u16,
            text_area.y + (row - c.area.scroll) as u16,
        ));
    }
    let hint = format!(
        " enter run · \\⏎ or alt+⏎ newline · esc cancel (keeps the draft) · {} chars",
        c.area.len()
    );
    f.render_widget(
        Paragraph::new(truncate(&hint, inner.width as usize)).style(Style::new().fg(DIM)),
        Rect {
            y: inner.y + inner.height - 1,
            height: 1,
            ..inner
        },
    );
    app.compose_chips = chips;
}

/// `→#12` when an issue's agent opened a PR.
fn pr_chip(a: &Agent) -> Option<String> {
    if a.origin.is_pr {
        return None;
    }
    let n = a.prs.first()?.rsplit('/').next()?;
    Some(format!("→#{n}"))
}

/// Two letters that say which CLI an agent is: `cc` Claude Code, `cx` Codex, `pi`.
fn backend_tag(backend: &str) -> String {
    match backend {
        "claude" => "cc".into(),
        "codex" => "cx".into(),
        other => other.chars().take(2).collect(),
    }
}

fn agent_row(a: &Agent, spinner: &str, now: u64, width: usize) -> Line<'static> {
    let (glyph, color) = state_mark(a, spinner);
    let what = a.origin.label();
    let tag = backend_tag(&a.backend);
    let right = format!("{:>4}", short_age(a.age_secs(now)));
    let chip = pr_chip(a).map(|c| format!("{c} "));
    let what_w = if what.is_empty() {
        0
    } else {
        what.chars().count() + 1
    };
    let used = 3
        + tag.chars().count()
        + 1
        + what_w
        + chip.as_ref().map_or(0, |c| c.chars().count())
        + right.chars().count()
        + 1;
    let room = width.saturating_sub(used);
    let head = truncate(&a.headline(), room);
    let pad = room.saturating_sub(head.chars().count());
    let head_style = match a.state {
        State::NeedsInput => Style::new().fg(Color::Yellow),
        State::Failed => Style::new().fg(Color::Red),
        State::Done => Style::new().fg(DIM),
        State::Running => Style::new(),
    };
    let mut spans = vec![
        Span::styled(format!(" {glyph} "), color),
        Span::styled(format!("{tag} "), DIM),
    ];
    if !what.is_empty() {
        spans.push(Span::styled(what, Color::Blue));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled(head, head_style));
    spans.push(Span::raw(" ".repeat(pad + 1)));
    if let Some(c) = chip {
        spans.push(Span::styled(c, Color::Cyan));
    }
    spans.push(Span::styled(right, DIM));
    Line::from(spans)
}

fn draw_agents(f: &mut Frame, app: &mut App, area: Rect) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(column_border(app, Pane::Agents))
        .title(Line::styled(
            if app.focus.is_some() {
                format!(
                    " Agents {}/{} ",
                    app.visible_agent_ids().len(),
                    app.agent_count()
                )
            } else if app.attention_count() > 0 {
                format!(" Agents {} ?{} ", app.agent_count(), app.attention_count())
            } else {
                format!(" Agents {} ", app.agent_count())
            },
            Style::new().bold(),
        ));
    let inner = block.inner(area);
    app.agent_area = inner;
    let (now, spinner) = (agents::now_secs(), app.spinner());
    let mut rows: Vec<ListItem> = vec![];
    let mut ids: Vec<Option<String>> = vec![];
    let mut sel_row = None;
    for (group, idxs) in app.agent_groups() {
        if !rows.is_empty() {
            rows.push(ListItem::new(Line::raw("")));
            ids.push(None);
        }
        let color = match group {
            agents::Group::Pinned => Color::Cyan,
            agents::Group::NeedsInput => Color::Yellow,
            agents::Group::Ready => Color::Green,
            agents::Group::Running => Color::Magenta,
            agents::Group::Done => DIM,
        };
        rows.push(ListItem::new(Line::from(vec![
            Span::styled(format!(" {}", group.title()), Style::new().bold().fg(color)),
            Span::styled(format!("  {}", idxs.len()), DIM),
        ])));
        ids.push(None);
        for i in idxs {
            let a = &app.agents[i];
            if app.agent_sel.as_deref() == Some(a.id.as_str()) {
                sel_row = Some(rows.len());
            }
            let mut item = ListItem::new(agent_row(a, spinner, now, inner.width as usize));
            if app.is_linked(Pane::Agents, &a.id) {
                item = item.style(Style::new().bg(LINK_BG));
            }
            rows.push(item);
            ids.push(Some(a.id.clone()));
        }
    }
    app.agent_row_ids = ids;
    if rows.is_empty() {
        f.render_widget(
            Paragraph::new(if app.focus.is_some() {
                "no agent linked\n\nz shows everything"
            } else {
                "no agents yet\n\nselect a PR or issue and press n"
            })
            .style(Style::new().fg(DIM))
            .alignment(Alignment::Center)
            .block(block),
            area,
        );
        return;
    }
    // Keep the group header in view when its first agent is selected.
    if let Some(sel) = sel_row {
        if app.agent_state.offset() >= sel.saturating_sub(1) {
            *app.agent_state.offset_mut() = sel.saturating_sub(1);
        }
    }
    app.agent_state.select(sel_row);
    let list = List::new(rows)
        .block(block)
        .highlight_style(selection_style(app, Pane::Agents));
    f.render_stateful_widget(list, area, &mut app.agent_state);
}

/// What an item or agent is linked to, as lines at the top of its details.
fn linked_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let l = &app.links;
    if l.issues.is_empty() && l.agents.is_empty() && l.prs.is_empty() {
        return vec![];
    }
    let (now, spinner) = (agents::now_secs(), app.spinner());
    let label = |s: &str| Span::styled(format!(" {s:<6}"), DIM);
    // Width of the marker `guess` adds, so a title can make room for it.
    let mark = |id: &str| {
        l.inferred
            .iter()
            .find(|(g, _)| g == id)
            .map_or(0, |(_, p)| format!("  inferred {p}%").chars().count())
    };
    let guess = |id: &str| {
        l.inferred
            .iter()
            .find(|(g, _)| g == id)
            .map(|(_, p)| Span::styled(format!("  inferred {p}%"), Style::new().fg(DIM).italic()))
    };
    let mut out = vec![detail::section("Linked", vec![], width)];
    for id in &l.issues {
        if let Some(i) = app.item_by_id(id) {
            let mut spans = vec![
                label("Issue"),
                Span::styled(format!("{} ", i.short()), Color::Blue),
                Span::raw(truncate(
                    &one_line(&i.title, 200),
                    width.saturating_sub(9 + i.short().chars().count() + mark(id)),
                )),
            ];
            spans.extend(guess(id));
            out.push(Line::from(spans));
        }
    }
    for id in &l.agents {
        if let Some(a) = app.agents.iter().find(|a| &a.id == id) {
            let (glyph, color) = state_mark(a, spinner);
            let mut spans = vec![
                label("Agent"),
                Span::styled(format!("{glyph} "), color),
                Span::styled(format!("{} ", backend_tag(&a.backend)), DIM),
                Span::raw(truncate(&a.headline(), width.saturating_sub(21 + mark(id)))),
                Span::styled(format!("  {}", short_age(a.age_secs(now))), DIM),
            ];
            spans.extend(guess(id));
            out.push(Line::from(spans));
        }
    }
    for id in &l.prs {
        if let Some(p) = app.item_by_id(id) {
            let mut spans = vec![
                label("PR"),
                ci_span(p.ci),
                Span::styled(format!(" {}#{} ", p.repo, p.number), Color::Blue),
                Span::raw(truncate(
                    &one_line(&p.title, 200),
                    width.saturating_sub(
                        12 + p.repo.chars().count() + p.number.to_string().len() + mark(id),
                    ),
                )),
            ];
            spans.extend(guess(id));
            out.push(Line::from(spans));
        }
    }
    out.push(Line::raw(""));
    out
}

/// The page of the selected agent: a fixed top (what it is, what it is linked to), the whole
/// conversation scrolling beneath it, and a reply bar that says how to answer.
fn draw_agent_page(f: &mut Frame, app: &mut App, area: Rect) {
    let border = column_border(app, Pane::Detail);
    let Some(a) = app.selected_agent().cloned() else {
        f.render_widget(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(border)
                .title(Line::styled(" Agent ", Style::new().bold())),
            area,
        );
        app.detail_area = area;
        app.reply_area = Rect::default();
        return;
    };
    app.detail_area = area;
    let inner = Block::bordered().inner(area);
    if inner.width < 12 || inner.height < 6 {
        f.render_widget(Block::bordered().border_style(border), area);
        app.reply_area = Rect::default();
        return;
    }
    if app.agent_page.as_deref() != Some(a.id.as_str()) {
        app.agent_page = Some(a.id.clone());
        app.detail_scroll = u16::MAX;
    }
    let now = agents::now_secs();
    let mut head = detail::agent_header(&a, app.spinner(), now, inner.width as usize);
    head.extend(
        linked_lines(app, inner.width as usize)
            .into_iter()
            .filter(|l| !l.spans.is_empty()),
    );
    let reply_h: u16 = if inner.height >= 14 { 3 } else { 1 };
    let head_h = (head.len() as u16 + 1).min(inner.height.saturating_sub(reply_h + 3));
    head.truncate(usize::from(head_h.saturating_sub(1)));
    let top = Rect {
        height: head_h.saturating_sub(1),
        ..inner
    };
    let rule = Rect {
        y: inner.y + head_h.saturating_sub(1),
        height: 1,
        ..inner
    };
    let reply = Rect {
        y: inner.y + inner.height - reply_h,
        height: reply_h,
        ..inner
    };
    let body = Rect {
        y: inner.y + head_h,
        height: inner.height - head_h - reply_h,
        ..inner
    };
    let text_area = Rect {
        width: body.width.saturating_sub(1),
        ..body
    };

    let t = app.transcript_for(&a, text_area.width);
    let max = t.rows.saturating_sub(text_area.height);
    let at_bottom = app.detail_scroll >= app.agent_max_scroll;
    let scroll = if at_bottom {
        max
    } else {
        app.detail_scroll.min(max)
    };
    app.detail_scroll = scroll;
    app.agent_max_scroll = max;
    app.turn_rows = t.turn_rows.clone();

    let position = if max == 0 {
        String::new()
    } else if scroll < max {
        format!(" ↓ {} more · End jumps to the latest ", max - scroll)
    } else {
        " latest ".to_string()
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title(Line::styled(
            format!(" Agent · {} ", a.backend),
            Style::new().bold(),
        ))
        .title(Line::styled(position, DIM).right_aligned());
    f.render_widget(block, area);
    f.render_widget(Paragraph::new(head), top);
    f.render_widget(
        Paragraph::new(Line::styled("─".repeat(rule.width as usize), DIM)),
        rule,
    );
    f.render_widget(
        Paragraph::new(Text::from(t.lines.clone()))
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        text_area,
    );
    if max > 0 {
        let mut state = ScrollbarState::new(usize::from(t.rows))
            .viewport_content_length(usize::from(text_area.height))
            .position(usize::from(scroll));
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .style(Style::new().fg(DIM)),
            body,
            &mut state,
        );
    }
    draw_reply_bar(f, app, &a, reply);
}

/// The strip under an agent's conversation: whether and how you can answer it.
fn draw_reply_bar(f: &mut Frame, app: &mut App, a: &Agent, area: Rect) {
    let blocked = app.message_block(a);
    let (color, line) = match (&blocked, a.state) {
        (Some(why), _) => (DIM, Line::styled(why.clone(), DIM)),
        (None, State::NeedsInput) => (
            Color::Yellow,
            Line::from(vec![
                Span::styled("› ", Style::new().bold().fg(Color::Yellow)),
                Span::styled(
                    format!("{} is waiting for your answer.  ", a.backend),
                    Style::new().bold().fg(Color::Yellow),
                ),
                Span::styled("Press Enter to reply", Style::new().bold()),
            ]),
        ),
        (None, _) => (
            Color::Cyan,
            Line::from(vec![
                Span::styled("› ", Style::new().bold().fg(Color::Cyan)),
                Span::styled(format!("Reply to {}.  ", a.backend), Style::new().fg(DIM)),
                Span::styled("Press Enter", Style::new().bold()),
            ]),
        ),
    };
    app.reply_area = area;
    if area.height >= 3 {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(color)
            .title_bottom(
                Line::styled(
                    " e rename · d done · * pin · [ ] messages · End latest ",
                    DIM,
                )
                .right_aligned(),
            );
        let inner = block.inner(area);
        f.render_widget(block, area);
        f.render_widget(Paragraph::new(line), inner);
    } else {
        f.render_widget(Paragraph::new(line), area);
    }
}

fn draw_header(f: &mut Frame, app: &mut App, area: Rect) {
    let mut spans = vec![Span::styled(" pane ", Style::new().bold())];
    if app.mine {
        spans.push(Span::styled("mine ", Color::Cyan));
    }
    if let Some(f) = &app.focus {
        spans.push(Span::styled(
            format!(" focus: {} ", f.label),
            Style::new().bold().fg(Color::Black).bg(Color::Cyan),
        ));
        spans.push(Span::styled(" z or esc shows everything ", DIM));
    }
    if !app.active_filter().is_empty() {
        spans.push(Span::styled(
            format!("/{} ", app.active_filter()),
            Color::Cyan,
        ));
    }
    let mut right = vec![];
    let running = app.running_count();
    if running > 0 {
        right.push(Span::styled(
            format!("{} {running} running   ", app.spinner()),
            Color::Magenta,
        ));
    }
    if let Some(err) = &app.fetch_error {
        right.push(Span::styled(
            format!("fetch failed: {}", truncate(err, 60)),
            Color::Red,
        ));
        if let Some(t) = app.last_ok {
            right.push(Span::styled(
                format!(" (data {} old)", short_duration(t.elapsed().as_secs())),
                DIM,
            ));
        }
        right.push(Span::styled("  ", DIM));
    }
    if let Some(r) = app.rate {
        right.push(Span::styled(format!("api {r}"), DIM));
    }
    right.push(Span::raw(" "));
    f.render_widget(Paragraph::new(Line::from(spans)), area);
    f.render_widget(
        Paragraph::new(Line::from(right)).alignment(Alignment::Right),
        area,
    );
}

/// The column title: its count, and for issues the view and how many stale ones it leaves out.
fn items_title(app: &App, tab: Tab, name: &str, open: usize) -> String {
    let mut t = if app.focus.is_some() {
        format!(" {name} {}/{open}", app.visible_of(tab).len())
    } else {
        format!(" {name} {open}")
    };
    if tab == Tab::Issues {
        t.push_str(&format!(" · {}", app.issue_view.name()));
        let hidden = app.stale_hidden();
        if hidden > 0 {
            t.push_str(&format!(" · {hidden} stale hidden"));
        }
    }
    t.push(' ');
    t
}

fn draw_items(f: &mut Frame, app: &mut App, area: Rect, tab: Tab) {
    let (pane, name, idx) = match tab {
        Tab::Issues => (Pane::Issues, "Issues", 0),
        Tab::Prs => (Pane::Prs, "PRs", 1),
    };
    let open = app
        .items_of(tab)
        .iter()
        .filter(|i| i.gone.is_none())
        .count();
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(column_border(app, pane))
        .title(Line::styled(
            items_title(app, tab, name, open),
            Style::new().bold(),
        ));
    let inner = block.inner(area);
    app.lists[idx].area = inner;
    let width = inner.width as usize;
    let show_author = width >= 60;

    let (mut rows, mut ids): (Vec<ListItem>, Vec<Option<String>>) = (vec![], vec![]);
    let mut sel_row = None;
    let mut sel_group_head = false;
    let mut last_repo = String::new();
    let groups: std::collections::HashMap<String, (String, String)> = app
        .items_of(tab)
        .iter()
        .map(|i| (i.id.clone(), app.group_info(tab, i)))
        .collect();
    let tree = app.rows_incl_folded(tab);
    let visible: Vec<&Item> = tree.iter().map(|(i, _)| *i).collect();
    let mut group_counts: std::collections::HashMap<&str, usize> = Default::default();
    for i in &visible {
        if i.gone.is_none() {
            *group_counts.entry(groups[&i.id].0.as_str()).or_default() += 1;
        }
        group_counts.entry(groups[&i.id].0.as_str()).or_default();
    }
    let sel = app.sel_of(tab).cloned();
    for (i, prefix) in &tree {
        let folded = app.is_folded(tab, &groups[&i.id].0);
        if groups[&i.id].0 != last_repo {
            last_repo = groups[&i.id].0.clone();
            let head = Line::from(vec![
                Span::styled(
                    format!(" {}{}", if folded { "▸ " } else { "" }, groups[&i.id].1),
                    Style::new().bold().fg(Color::Yellow),
                ),
                Span::styled(format!("  {}", group_counts[groups[&i.id].0.as_str()]), DIM),
            ]);
            rows.push(ListItem::new(head));
            ids.push(None);
        }
        if folded {
            continue;
        }
        if sel.as_deref() == Some(i.id.as_str()) {
            sel_row = Some(rows.len());
            sel_group_head = ids.last().is_some_and(|id| id.is_none());
        }
        let fresh = app.fresh.contains(&i.id);
        let busy = app.agent_badge(i);
        let line = item_line(i, fresh, width, show_author, busy, prefix);
        let mut item = ListItem::new(line);
        if app.is_linked(pane, &i.id) {
            item = item.style(Style::new().bg(LINK_BG));
        }
        rows.push(item);
        ids.push(Some(i.id.clone()));
    }
    app.lists[idx].row_ids = ids;
    app.lists[idx].state.select(sel_row);
    // Keep a group's header in view when its first row is selected.
    if let (Some(sel), true) = (sel_row, sel_group_head) {
        let head = sel - 1;
        if app.lists[idx].state.offset() > head {
            *app.lists[idx].state.offset_mut() = head;
        }
    }

    if rows.is_empty() {
        if app.last_ok.is_none() {
            draw_loading(f, app, area, block);
        } else {
            f.render_widget(
                Paragraph::new(if app.focus.is_some() {
                    "nothing linked"
                } else {
                    "nothing open"
                })
                .style(Style::new().fg(DIM))
                .alignment(Alignment::Center)
                .block(block),
                area,
            );
        }
        return;
    }
    let list = List::new(rows)
        .block(block)
        .highlight_style(selection_style(app, pane));
    f.render_stateful_widget(list, area, &mut app.lists[idx].state);
}

/// The go-to search window: a query line and the matching issues, agents and PRs.
fn draw_goto(f: &mut Frame, app: &mut App, area: Rect) {
    let Mode::Goto(g) = &app.mode else {
        return;
    };
    let (input, sel) = (g.input.clone(), g.sel);
    let rows = app.goto_rows(&input);
    let w = area.width.saturating_sub(4).clamp(30, 100);
    let h = (area.height * 6 / 10)
        .clamp(8, area.height.saturating_sub(2).max(8))
        .min(area.height);
    let r = Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w.min(area.width),
        height: h,
    };
    f.render_widget(Clear, r);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Color::Yellow)
        .title(Line::styled(
            " go to ",
            Style::new().bold().fg(Color::Yellow),
        ));
    let inner = block.inner(r);
    f.render_widget(block, r);
    if inner.height < 3 {
        return;
    }
    let hint = if input.is_empty() {
        "   linked to the selection · type to search issues, agents and PRs"
    } else {
        ""
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" › ", Style::new().bold().fg(Color::Yellow)),
            Span::raw(input.clone()),
            Span::styled("█", DIM),
            Span::styled(hint, DIM),
        ])),
        Rect { height: 1, ..inner },
    );
    let list_area = Rect {
        y: inner.y + 2,
        height: inner.height.saturating_sub(3),
        ..inner
    };
    let width = list_area.width as usize;
    let items: Vec<ListItem> = rows
        .iter()
        .map(|r| {
            let (tag, color) = match r.pane {
                Pane::Issues => ("issue", Color::Green),
                Pane::Agents => ("agent", Color::Magenta),
                _ => ("pr   ", Color::Blue),
            };
            let note = r.note.clone();
            let room = width.saturating_sub(12 + note.chars().count());
            Line::from(vec![
                Span::styled(if r.linked { " ◆ " } else { "   " }, Color::Cyan),
                Span::styled(format!("{tag} "), color),
                Span::raw(truncate(&r.title, room)),
                Span::styled(format!("  {note}"), DIM),
            ])
            .into()
        })
        .collect();
    let mut state = ListState::default();
    if !rows.is_empty() {
        state.select(Some(sel.min(rows.len() - 1)));
    }
    if rows.is_empty() {
        f.render_widget(
            Paragraph::new(if input.is_empty() {
                "nothing is linked to the selection yet: type to search"
            } else {
                "no matches"
            })
            .style(Style::new().fg(DIM)),
            list_area,
        );
    } else {
        f.render_stateful_widget(
            List::new(items).highlight_style(Style::new().bg(SEL_BG).bold()),
            list_area,
            &mut state,
        );
    }
    f.render_widget(
        Paragraph::new(" enter go · ↑↓ choose · esc cancel · ◆ linked to the selection")
            .style(Style::new().fg(DIM)),
        Rect {
            y: inner.y + inner.height - 1,
            height: 1,
            ..inner
        },
    );
}

fn one_line(s: &str, max: usize) -> String {
    truncate(&s.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

fn loading_lines(app: &App) -> Vec<Line<'static>> {
    let spin = app.spinner();
    let mut out = vec![Line::styled(
        "Loading your pull requests and issues",
        Style::new().bold(),
    )];
    out.push(Line::raw(""));
    out.push(match (&app.viewer, &app.viewer_err) {
        (Some(v), _) => Line::from(vec![
            Span::styled("✓ ", Color::Green),
            Span::raw(format!("Signed in to GitHub as @{v}")),
        ]),
        (None, Some(e)) => Line::from(vec![
            Span::styled("✗ ", Color::Red),
            Span::styled(
                format!("gh is not signed in: {}", one_line(e, 48)),
                Color::Red,
            ),
        ]),
        (None, None) => Line::from(vec![
            Span::styled(format!("{spin} "), Color::Yellow),
            Span::raw("Checking GitHub sign-in via gh"),
        ]),
    });
    out.push(match (&app.fetch_error, app.progress) {
        (Some(_), _) if app.viewer_err.is_some() => Line::raw(""),
        (Some(e), _) => Line::from(vec![
            Span::styled("✗ ", Color::Red),
            Span::styled(
                format!("Could not load from GitHub: {}", one_line(e, 48)),
                Color::Red,
            ),
        ]),
        (None, Some((done, total))) => Line::from(vec![
            Span::styled(format!("{spin} "), Color::Yellow),
            Span::raw(format!(
                "Fetching from GitHub ({done}/{total} searches done)"
            )),
        ]),
        (None, None) => Line::from(vec![
            Span::styled(format!("{spin} "), Color::Yellow),
            Span::raw("Starting"),
        ]),
    });
    out.push(Line::raw(""));
    out.push(if app.fetch_error.is_some() {
        Line::styled(
            "Check `gh auth status`. pane retries automatically, or press r.",
            DIM,
        )
    } else {
        Line::styled(
            "The first load takes a few seconds; after that pane refreshes in the background.",
            DIM,
        )
    });
    out
}

fn draw_loading(f: &mut Frame, app: &App, area: Rect, block: Block<'_>) {
    let lines = loading_lines(app);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let widest = lines.iter().map(Line::width).max().unwrap_or(0) as u16;
    let width = widest.min(inner.width).min(80);
    let top = inner.height.saturating_sub(lines.len() as u16) / 2;
    let rect = Rect {
        x: inner.x + (inner.width - width) / 2,
        y: inner.y + top,
        width,
        height: inner.height - top,
    };
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), rect);
}

pub(crate) fn badge(text: String, color: Color) -> Span<'static> {
    Span::styled(format!(" {text} "), Style::new().fg(Color::Black).bg(color))
}

fn rows_before(lines: &[Line<'static>], upto: usize, width: u16) -> u16 {
    if upto == 0 {
        return 0;
    }
    let p = Paragraph::new(Text::from(lines[..upto].to_vec())).wrap(Wrap { trim: false });
    p.line_count(width) as u16
}

fn draw_detail(f: &mut Frame, app: &mut App, area: Rect) {
    if app.show_agent {
        draw_agent_page(f, app, area);
        return;
    }
    let border = column_border(app, Pane::Detail);
    let Some(item) = app.selected_item() else {
        f.render_widget(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(border),
            area,
        );
        app.detail_area = area;
        return;
    };
    let kind = if item.kind == Kind::Pr { "PR" } else { "Issue" };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title(Line::from(vec![
            Span::styled(format!(" {kind} "), Style::new().bold()),
            Span::styled(
                if item.source == crate::gh::Source::Linear {
                    format!("{} ", item.ident)
                } else {
                    format!("{}#{} ", item.repo_full, item.number)
                },
                Color::Blue,
            ),
        ]));
    let inner = block.inner(area);
    app.detail_area = area;
    f.render_widget(block, area);
    app.check_hits.clear();

    let view = if let Some(d) = app.details.get(&item.id) {
        let diff = app.diffs.get(&item.id).map(|(_, t)| t.as_str());
        let err = app.diff_err.get(&item.id).map(String::as_str);
        detail::build(
            &item,
            d,
            diff,
            err,
            inner.width as usize,
            linked_lines(app, inner.width as usize),
            if item.gone.is_none() {
                app.merge_block_reason(&item)
            } else {
                None
            }
            .as_deref(),
        )
    } else if let Some(e) = app.detail_err.get(&item.id) {
        DetailView::plain(Text::from(vec![Line::styled(
            format!("failed to load: {e}"),
            Color::Red,
        )]))
    } else {
        DetailView::plain(Text::styled(format!("{} loading…", app.spinner()), DIM))
    };

    // Everything before the diff may wrap; diff rows are pre-fitted to one row each, so
    // offsets inside it are plain line arithmetic rather than a wrap pass over thousands of lines.
    let lines = &view.text.lines;
    let (total, diff_row) = match view.diff_line {
        Some(dl) => {
            let before = rows_before(lines, dl, inner.width);
            (before + (lines.len() - dl) as u16, before)
        }
        None => (
            Paragraph::new(view.text.clone())
                .wrap(Wrap { trim: false })
                .line_count(inner.width) as u16,
            0,
        ),
    };
    app.detail_scroll = app.detail_scroll.min(total.saturating_sub(inner.height));
    app.diff_row = diff_row;
    app.file_rows = match view.diff_line {
        Some(dl) => view
            .file_lines
            .iter()
            .map(|l| diff_row + (*l - dl) as u16)
            .collect(),
        None => vec![],
    };

    for (line, url) in &view.check_lines {
        let row = rows_before(&view.text.lines, *line, inner.width);
        if row >= app.detail_scroll && row - app.detail_scroll < inner.height {
            let rect = Rect {
                x: inner.x,
                y: inner.y + row - app.detail_scroll,
                width: inner.width,
                height: 1,
            };
            app.check_hits.push((rect, url.clone()));
        }
    }

    let p = Paragraph::new(view.text)
        .wrap(Wrap { trim: false })
        .scroll((app.detail_scroll, 0));
    f.render_widget(p, inner);
}

fn keys(pairs: &[(&str, &str)]) -> Vec<Span<'static>> {
    let mut v = vec![];
    for (k, d) in pairs {
        v.push(Span::styled(
            format!(" {k}"),
            Style::new().bold().fg(Color::Yellow),
        ));
        v.push(Span::styled(format!(" {d} "), DIM));
    }
    v
}

/// A note naming search terms that were not understood, for the filter line.
fn filter_problems(app: &App) -> String {
    let tab = match app.subject_pane() {
        Pane::Issues => Tab::Issues,
        Pane::Prs => Tab::Prs,
        _ => return String::new(),
    };
    let bad = app.filter_problems(tab);
    if bad.is_empty() {
        String::new()
    } else {
        format!("   not understood: {}", bad.join(" "))
    }
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let right = if matches!(app.mode, Mode::Normal) {
        refresh_spans(app)
    } else {
        vec![]
    };
    let line = match &app.mode {
        Mode::Filter => Line::from(vec![
            Span::styled(" /", Color::Cyan),
            Span::raw(app.active_filter().to_string()),
            Span::styled("█", DIM),
            Span::styled("   enter keep · esc clear", DIM),
            Span::styled(filter_problems(app), Style::new().fg(Color::Red)),
        ]),
        Mode::Compose(_) => Line::styled(" writing an agent prompt", DIM),
        Mode::Goto(_) => Line::styled(" go to: issues, agents and PRs", DIM),
        Mode::StopAgent(id) => {
            let what = app
                .agents
                .iter()
                .find(|a| &a.id == id)
                .map(|a| format!("{} on {}#{}", a.backend, a.origin.repo, a.origin.number))
                .unwrap_or_default();
            Line::from(vec![
                Span::styled(
                    format!(" Stop {what}? "),
                    Style::new().bold().fg(Color::Yellow),
                ),
                Span::styled("y/N", DIM),
            ])
        }
        Mode::Rename(_) => Line::from(vec![
            Span::styled(" name: ", Color::Cyan),
            Span::raw(app.input.clone()),
            Span::styled("█", DIM),
            Span::styled("   enter save · empty resets · esc cancel", DIM),
        ]),
        Mode::Comment => Line::from(vec![
            Span::styled(" comment: ", Color::Cyan),
            Span::raw(app.input.clone()),
            Span::styled("█", DIM),
            Span::styled("   enter send · esc cancel", DIM),
        ]),
        Mode::Confirm(op) => {
            let what = match op {
                crate::gh::Op::Approve => "Approve".to_string(),
                crate::gh::Op::Merge(m) => format!("Merge ({m})"),
                crate::gh::Op::Close => "Close".to_string(),
                crate::gh::Op::Ready => "Mark ready for review".to_string(),
                crate::gh::Op::Draft => "Convert to draft".to_string(),
                crate::gh::Op::Comment(_) => "Comment".to_string(),
            };
            let target = app.selected_item().map(|i| i.short()).unwrap_or_default();
            Line::from(vec![
                Span::styled(
                    format!(" {what} {target}? "),
                    Style::new().bold().fg(Color::Yellow),
                ),
                Span::styled("y/N", DIM),
            ])
        }
        _ => match &app.status {
            Some(s) => Line::styled(
                format!(
                    " {}",
                    truncate(&s.text, reserve_for_status(area.width, &right))
                ),
                if s.error { Color::Red } else { Color::Green },
            ),
            None => {
                let mut p = vec![
                    ("←→", "column"),
                    ("g", "go to"),
                    (
                        "z",
                        if app.focus.is_some() {
                            "unfocus"
                        } else {
                            "focus"
                        },
                    ),
                    ("o", "browser"),
                ];
                let has_agent = app
                    .selected_item()
                    .is_some_and(|i| !app.agents_for(&i).is_empty());
                let talk = if has_agent {
                    "message agent"
                } else {
                    "new agent"
                };
                match app.subject_pane() {
                    Pane::Agents => {
                        let verb = match app.selected_agent() {
                            Some(a) if a.is_running() => "(running)",
                            Some(a) if a.state == State::NeedsInput => "answer",
                            _ => "message",
                        };
                        p.extend([("↑↓", "move"), ("enter", verb)]);
                        match app.selected_agent().map(|a| a.is_running()) {
                            Some(true) => p.push(("x", "stop")),
                            Some(false) => p.push(("x", "dismiss")),
                            None => {}
                        }
                        p.extend([
                            ("n", "new"),
                            ("e", "rename"),
                            ("p", "pending"),
                            ("/", "filter"),
                        ]);
                    }
                    _ => p.extend([
                        (
                            "↑↓",
                            if app.pane == Pane::Detail {
                                "scroll"
                            } else {
                                "move"
                            },
                        ),
                        ("enter", talk),
                        ("tab", "next column"),
                        ("/", "filter"),
                    ]),
                }
                if app.pane == Pane::Detail && app.tab == Tab::Prs && !app.show_agent {
                    p.extend([("d", "diff"), ("]", "next file")]);
                }
                p.push(("<>", "resize"));
                if app.tab == Tab::Prs {
                    p.extend([("a", "approve"), ("m", "merge"), ("r", "repair")]);
                    if let Some(item) = app.selected_item().filter(|i| i.gone.is_none()) {
                        p.push(("w", if item.draft { "ready" } else { "draft" }));
                    }
                    let open_threads = app
                        .selected_item()
                        .and_then(|i| i.rabbit)
                        .is_some_and(|r| r.unresolved > 0);
                    if open_threads {
                        p.push(("t", "coderabbit"));
                    }
                }
                p.extend([("c", "comment"), ("?", "help")]);
                let budget = (area.width as usize).saturating_sub(right_width(&right) + 2);
                Line::from(keys(&fit_hints(&p, budget)))
            }
        },
    };
    f.render_widget(Paragraph::new(line), area);
    if !right.is_empty() {
        f.render_widget(
            Paragraph::new(Line::from(right)).alignment(Alignment::Right),
            area,
        );
    }
}

fn right_width(spans: &[Span]) -> usize {
    if spans.is_empty() {
        0
    } else {
        spans.iter().map(Span::width).sum::<usize>() + 1
    }
}

fn reserve_for_status(width: u16, right: &[Span]) -> usize {
    (width as usize).saturating_sub(right_width(right) + 3)
}

/// Keeps as many hints as fit in `budget` columns, dropping the least important first.
/// Importance runs: help, open, move, answer, repair, coderabbit, approve, merge, agent, then the rest.
fn fit_hints<'a>(pairs: &[(&'a str, &'a str)], budget: usize) -> Vec<(&'a str, &'a str)> {
    const ORDER: [&str; 24] = [
        "?", "enter", "←→", "↑↓", "g", "z", "tab", "r", "t", "a", "m", "n", "w", "x", "c", "p",
        "e", "v", "*", "/", "d", "]", "<>", "o",
    ];
    let rank = |k: &str| ORDER.iter().position(|o| *o == k).unwrap_or(ORDER.len());
    let mut by_rank: Vec<usize> = (0..pairs.len()).collect();
    by_rank.sort_by_key(|i| rank(pairs[*i].0));
    let mut keep = vec![false; pairs.len()];
    let mut used = 0;
    for i in by_rank {
        let w = pairs[i].0.chars().count() + pairs[i].1.chars().count() + 3;
        if used + w > budget {
            continue;
        }
        used += w;
        keep[i] = true;
    }
    pairs
        .iter()
        .zip(keep)
        .filter(|(_, k)| *k)
        .map(|(p, _)| *p)
        .collect()
}

/// Refresh state for the bottom bar, plus any repos being refreshed after an action.
fn refresh_spans(app: &App) -> Vec<Span<'static>> {
    let mut spans = main_refresh_spans(app);
    if let Some(text) = app.judge_summary() {
        spans.insert(0, Span::styled(format!("{text}   "), DIM));
    }
    if !app.repo_refreshing.is_empty() && !app.loading {
        let mut names: Vec<&str> = app
            .repo_refreshing
            .iter()
            .map(|r| r.rsplit('/').next().unwrap_or(r))
            .collect();
        names.sort_unstable();
        spans.insert(
            0,
            Span::styled(
                format!("{} {}   ", app.spinner(), names.join(", ")),
                Color::Yellow,
            ),
        );
    }
    spans
}

/// Age of the data, time to the next refresh, or progress.
fn main_refresh_spans(app: &App) -> Vec<Span<'static>> {
    if app.demo {
        return vec![Span::styled("demo data · no refresh ", DIM)];
    }
    if app.loading {
        let what = match app.progress {
            Some((done, total)) => format!("refreshing {done}/{total} "),
            None => "refreshing ".to_string(),
        };
        return vec![Span::styled(
            format!("{} {what}", app.spinner()),
            Color::Yellow,
        )];
    }
    let next = app
        .next_refresh_in()
        .map(|d| format!(" · next in {}", short_duration(d.as_secs())))
        .unwrap_or_default();
    if app.fetch_error.is_some() {
        let retry = app
            .next_refresh_in()
            .map(|d| format!("retry in {}", short_duration(d.as_secs())))
            .unwrap_or_default();
        return vec![Span::styled(
            format!("✗ refresh failed · {retry} "),
            Color::Red,
        )];
    }
    match app.last_ok {
        Some(t) => vec![Span::styled(
            format!("↻ {} ago{next} ", short_duration(t.elapsed().as_secs())),
            DIM,
        )],
        None => vec![],
    }
}

/// How long ago, in the coarsest unit that still reads well: `45s`, `12m`, `5h`, `171d`.
pub fn short_age(secs: u64) -> String {
    match secs {
        0..=99 => format!("{secs}s"),
        100..=5999 => format!("{}m", secs / 60),
        6000..=172_799 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// `45s`, `2m`, `1h`: coarse enough that it only changes when it should be read.
pub fn short_duration(secs: u64) -> String {
    match secs {
        0..=99 => format!("{secs}s"),
        100..=5999 => format!("{}m", secs / 60),
        _ => format!("{}h", secs / 3600),
    }
}

fn draw_help(f: &mut Frame, area: Rect) {
    let rows = [
        ("← →  h l", "move between issues, agents, PRs, details"),
        ("↑↓ j k", "move in a column; scroll in the details"),
        ("home end", "first / last"),
        ("enter", "talk: message the agent here, or start one"),
        ("g", "go to: search issues, agents and PRs"),
        ("z", "focus: show only what is linked to the selection"),
        ("tab", "next of issues / agents / PRs (shift: back)"),
        ("1 2 3", "jump to issues / agents / PRs"),
        ("/", "filter the focused column"),
        ("esc", "clear the filter / back to the list"),
        ("space b", "scroll the details (page)"),
        (
            "ctrl-d ctrl-u",
            "scroll an agent's conversation by half a page, from any column",
        ),
        ("< >  , .", "shrink / grow the focused column"),
        ("drag", "a column border to resize"),
        ("n", "new agent on the selected issue or PR"),
        ("s", "message the agent here (never starts one)"),
        ("e", "rename the selected agent"),
        (
            "d",
            "agent: mark done (moves to Done until it has new activity); again to undo",
        ),
        ("*", "agent: pin to the top of the column; again to unpin"),
        ("v", "issues view: attention, team, state, priority, recent"),
        ("-  =", "fold the selected group / open all groups"),
        ("p", "next agent that needs input"),
        ("x", "close PR / issue (confirm); stop or dismiss agent"),
        ("i", "only my items"),
        ("u  F5", "update now"),
        ("o", "open in browser"),
        ("y", "copy URL"),
        ("f", "open first failing check"),
        ("d", "jump to diff (PR details)"),
        (
            "] [",
            "next / previous file in a diff, or message in an agent's conversation",
        ),
        ("a", "approve PR (confirm)"),
        ("m", "merge PR (confirm)"),
        ("w", "toggle draft / ready for review (confirm)"),
        ("c", "comment"),
        ("r", "repair: run an agent on the PR"),
        ("t", "resolve CodeRabbit threads with an agent"),
        ("q", "quit"),
        ("", "letters are not case sensitive"),
    ];
    let line_of = |(k, d): &(&str, &str)| {
        Line::from(vec![
            Span::styled(format!(" {k:<10}"), Style::new().bold().fg(Color::Yellow)),
            Span::raw(d.to_string()),
        ])
    };
    let two = area.width >= 110;
    let cols: Vec<Vec<Line>> = if two {
        let half = rows.len().div_ceil(2);
        rows.chunks(half)
            .map(|c| c.iter().map(line_of).collect())
            .collect()
    } else {
        vec![rows.iter().map(line_of).collect()]
    };
    let tall = cols.iter().map(Vec::len).max().unwrap_or(0) as u16;
    let h = (tall + 2).min(area.height);
    let w = (if two { 108 } else { 54 }).min(area.width);
    let r = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    };
    f.render_widget(Clear, r);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Color::Yellow)
        .title(" keys ");
    let inner = block.inner(r);
    f.render_widget(block, r);
    let n = cols.len() as u16;
    for (i, lines) in cols.into_iter().enumerate() {
        let cw = inner.width / n;
        f.render_widget(
            Paragraph::new(lines),
            Rect {
                x: inner.x + cw * i as u16,
                width: cw,
                ..inner
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{Agent, Origin, State};
    use crate::config::Config;
    use crate::gh::Snapshot;
    use chrono::Duration;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use std::sync::Arc;

    fn sample(n: u64, repo: &str, ci: Ci) -> Item {
        Item {
            id: format!("id{n}"),
            kind: Kind::Pr,
            number: n,
            title: format!("Add feature number {n}"),
            url: format!("https://github.com/o/{repo}/pull/{n}"),
            repo: repo.into(),
            repo_full: format!("o/{repo}"),
            author: "will".into(),
            updated_at: Utc::now() - Duration::hours(n as i64),
            draft: n == 3,
            review: Some("APPROVED".into()),
            ci,
            gone: None,
            labels: vec![],
            head: String::new(),
            base: String::new(),
            comments: 0,
            default_branch: "main".into(),
            rabbit: None,
            closes: vec![],
            source: crate::gh::Source::Github,
            ident: String::new(),
            mine: false,
            triage: Default::default(),
        }
    }

    fn render(app: &mut App, w: u16, h: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        let buf = term.backend().buffer().clone();
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn app_with_items() -> App {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, Arc::new(tokio::sync::Notify::new()));
        app.update(crate::app::Msg::List(Ok(Snapshot {
            prs: vec![
                sample(1, "tool", Ci::Success),
                sample(2, "tool", Ci::Failure),
                sample(3, "engine", Ci::Pending),
            ],
            issues: vec![],
            rate_remaining: Some(4900),
        })));
        app
    }

    #[test]
    fn age_buckets() {
        let now = Utc::now();
        assert_eq!(age(now - Duration::seconds(30), now), "now");
        assert_eq!(age(now - Duration::minutes(5), now), "5m");
        assert_eq!(age(now - Duration::hours(5), now), "5h");
        assert_eq!(age(now - Duration::days(4), now), "4d");
    }

    #[tokio::test]
    async fn list_renders_groups_and_rows() {
        let mut app = app_with_items();
        let out = render(&mut app, 90, 12);
        assert!(out.contains("tool"));
        assert!(out.contains("engine"));
        assert!(out.contains("#2"));
        assert!(out.contains("PRs 3"));
    }

    #[tokio::test]
    async fn first_row_of_a_group_keeps_its_header_visible() {
        let mut app = app_with_items();
        render(&mut app, 90, 12);
        let first = app.lists[1].row_ids.iter().flatten().next().cloned();
        app.selected = first;
        *app.lists[1].state.offset_mut() = 1;
        let out = render(&mut app, 90, 12);
        assert_eq!(
            app.lists[1].state.offset(),
            0,
            "header row is scrolled into view"
        );
        assert!(out.contains("tool") || out.contains("engine"));
    }

    #[tokio::test]
    async fn narrow_detail_replaces_list() {
        let mut app = app_with_items();
        app.pane = Pane::Detail;
        let out = render(&mut app, 80, 12);
        assert!(out.contains("PR"));
        assert!(out.contains("loading"));
    }

    #[test]
    fn truncate_adds_ellipsis() {
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 4), "abc");
    }

    #[tokio::test]
    async fn wide_layout_shows_list_and_detail() {
        let mut app = app_with_items();
        app.detail_open = true;
        let out = render(&mut app, 130, 14);
        assert!(out.contains("engine"));
        assert!(out.contains("loading"));
    }

    #[tokio::test]
    async fn help_overlay_lists_keys() {
        let mut app = app_with_items();
        app.mode = Mode::Help;
        let out = render(&mut app, 120, 30);
        assert!(out.contains("approve PR"));
        assert!(out.contains("repair"));
        assert!(!out.contains("C  "));
    }

    fn detail_with_checks() -> crate::gh::Detail {
        use crate::gh::{Check, Detail};
        Detail {
            state: "OPEN".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            body: "hello".into(),
            head: "feature".into(),
            base: "main".into(),
            mergeable: "MERGEABLE".into(),
            merge_state: "CLEAN".into(),
            additions: 3,
            deletions: 1,
            files: 1,
            labels: vec![],
            assignees: vec![],
            requested: vec![],
            reviews: vec![],
            checks: vec![
                Check {
                    name: "lint".into(),
                    ci: Ci::Failure,
                    url: Some("https://ci/lint".into()),
                },
                Check {
                    name: "test".into(),
                    ci: Ci::Success,
                    url: Some("https://ci/test".into()),
                },
                Check {
                    name: "no-link".into(),
                    ci: Ci::Success,
                    url: None,
                },
            ],
            comments: vec![],
            rabbit_threads: vec![],
            fetched: std::time::Instant::now(),
        }
    }

    fn sample_diff(adds: usize) -> String {
        let mut d =
            format!("diff --git a/f.rs b/f.rs\n--- a/f.rs\n+++ b/f.rs\n@@ -1,0 +1,{adds} @@\n");
        for n in 0..adds {
            d.push_str(&format!("+line {n}\n"));
        }
        d
    }

    fn app_with_detail(diff: &str) -> App {
        let mut app = app_with_items();
        app.selected = Some("id1".into());
        app.detail_open = true;
        app.details.insert("id1".into(), detail_with_checks());
        app.diffs
            .insert("id1".into(), (std::time::Instant::now(), diff.into()));
        app
    }

    #[tokio::test]
    async fn checks_with_urls_are_clickable() {
        let mut app = app_with_detail(&sample_diff(1));
        let out = render(&mut app, 130, 40);
        assert!(out.contains("lint"));
        assert_eq!(app.check_hits.len(), 2);
        let (rect, url) = app.check_hits[0].clone();
        assert_eq!(url, "https://ci/lint");
        let pos = ratatui::layout::Position {
            x: rect.x + 2,
            y: rect.y,
        };
        assert_eq!(app.check_url_at(pos).as_deref(), Some("https://ci/lint"));
        let row_text: String = out.lines().nth(rect.y as usize).unwrap().to_string();
        assert!(row_text.contains("lint"), "hit row was: {row_text}");
    }

    #[tokio::test]
    async fn diff_is_at_the_bottom_and_reachable_by_scrolling() {
        let diff = sample_diff(80);
        let mut app = app_with_detail(&diff);
        let top = render(&mut app, 130, 30);
        assert!(!top.contains("line 79"));
        assert!(app.diff_row > 0);
        app.detail_scroll = u16::MAX;
        let bottom = render(&mut app, 130, 30);
        assert!(bottom.contains("line 79"));
    }

    #[tokio::test]
    async fn clicks_follow_scrolling() {
        let diff = sample_diff(80);
        let mut app = app_with_detail(&diff);
        render(&mut app, 130, 30);
        assert_eq!(app.check_hits.len(), 2);
        app.detail_scroll = app.diff_row;
        render(&mut app, 130, 30);
        assert!(app.check_hits.is_empty());
    }

    #[tokio::test]
    async fn diff_error_is_shown() {
        let mut app = app_with_detail("");
        app.diffs.clear();
        app.diff_err.insert("id1".into(), "too large".into());
        app.detail_scroll = u16::MAX;
        let out = render(&mut app, 130, 30);
        assert!(out.contains("failed to load diff: too large"));
    }

    fn fresh_app() -> App {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        App::new(Config::default(), tx, Arc::new(tokio::sync::Notify::new()))
    }

    #[tokio::test]
    async fn first_load_shows_loading_screen() {
        let mut app = fresh_app();
        let out = render(&mut app, 100, 20);
        assert!(out.contains("Loading your pull requests and issues"));
        assert!(out.contains("Checking GitHub sign-in"));
    }

    #[tokio::test]
    async fn loading_screen_reports_progress_and_auth() {
        let mut app = fresh_app();
        app.update(crate::app::Msg::Viewer(Ok("octocat".into())));
        app.update(crate::app::Msg::Progress(3, 8));
        let out = render(&mut app, 100, 20);
        assert!(out.contains("Signed in to GitHub as @octocat"));
        assert!(out.contains("3/8 searches done"));
    }

    #[tokio::test]
    async fn loading_screen_explains_fetch_failure() {
        let mut app = fresh_app();
        app.update(crate::app::Msg::Viewer(Ok("octocat".into())));
        app.update(crate::app::Msg::List(Err("HTTP 401".into())));
        let out = render(&mut app, 100, 20);
        assert!(out.contains("Could not load from GitHub: HTTP 401"));
        assert!(out.contains("gh auth status"));
    }

    #[tokio::test]
    async fn loading_screen_explains_missing_sign_in() {
        let mut app = fresh_app();
        app.update(crate::app::Msg::List(Err("HTTP 401".into())));
        app.update(crate::app::Msg::Viewer(Err("not logged in".into())));
        let out = render(&mut app, 100, 20);
        assert!(out.contains("gh is not signed in: not logged in"));
        assert!(!out.contains("Could not load"));
    }

    #[tokio::test]
    async fn spinner_advances_with_ticks() {
        let mut app = fresh_app();
        let a = app.spinner();
        app.update(crate::app::Msg::Tick);
        assert_ne!(a, app.spinner());
    }

    fn labeled(n: u64, names: &[&str]) -> Item {
        let mut i = sample(n, "tool", Ci::Success);
        i.labels = names
            .iter()
            .map(|n| Label {
                name: n.to_string(),
                rgb: (0xd7, 0x3a, 0x4a),
            })
            .collect();
        i
    }

    #[test]
    fn nearest_256_maps_corners() {
        assert_eq!(nearest_256(0, 0, 0), 16);
        assert_eq!(nearest_256(255, 255, 255), 231);
        assert_eq!(nearest_256(255, 0, 0), 196);
    }

    #[test]
    fn label_text_contrasts_with_background() {
        assert_eq!(label_fg((255, 255, 0)), Color::Black);
        assert_eq!(label_fg((0, 0, 128)), Color::White);
    }

    #[test]
    fn chips_that_do_not_fit_are_counted() {
        let labels: Vec<Label> = ["alpha", "beta", "gamma", "delta"]
            .iter()
            .map(|n| Label {
                name: n.to_string(),
                rgb: (1, 2, 3),
            })
            .collect();
        let (spans, hidden) = fit_chips(&labels, 20);
        assert!(hidden > 0);
        assert!(spans.len() / 2 + hidden == 4);
        let (all, none) = fit_chips(&labels, 200);
        assert_eq!(none, 0);
        assert_eq!(all.len(), 8);
        assert_eq!(fit_chips(&labels, 0).0.len(), 0);
    }

    #[test]
    fn row_shows_labels_without_exceeding_width() {
        let item = labeled(1, &["bug", "needs-review", "a-very-long-label-name-indeed"]);
        for width in [60usize, 80, 120] {
            let line = item_line(&item, false, width, true, None, "");
            assert!(line.width() <= width, "width {width}: {}", line.width());
        }
        let wide = item_line(&item, false, 120, true, None, "");
        let text: String = wide.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("bug"));
        assert!(text.contains("Add feature number 1"));
    }

    #[test]
    fn narrow_rows_skip_labels() {
        let line = item_line(&labeled(1, &["bug"]), false, 50, true, None, "");
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(!text.contains("bug"));
    }

    #[tokio::test]
    async fn detail_shows_label_chips() {
        let mut app = app_with_detail(&sample_diff(1));
        app.details.get_mut("id1").unwrap().labels = vec![Label {
            name: "needs-review".into(),
            rgb: (1, 2, 3),
        }];
        let out = render(&mut app, 130, 30);
        assert!(out.contains("needs-review"));
    }

    #[tokio::test]
    async fn the_prompt_editor_is_a_modal_with_the_prompt_and_keys() {
        let mut app = app_with_items();
        app.edit_agent_prompt("rebase and fix checks".into());
        let out = render(&mut app, 120, 30);
        assert!(out.contains("New agent on tool#"), "{out}");
        assert!(out.contains("rebase and fix checks"));
        assert!(out.contains("enter run"));
        assert!(out.contains("[x] claude"), "the default agent is checked");
    }

    #[tokio::test]
    async fn long_prompts_wrap_inside_the_modal_and_keep_the_end_visible() {
        let mut app = app_with_items();
        let long = format!("{} THE-END", "word ".repeat(300));
        app.edit_agent_prompt(long);
        let out = render(&mut app, 100, 30);
        assert!(out.contains("THE-END"), "the cursor row scrolls into view");
        for line in out.lines() {
            assert!(line.chars().count() <= 100);
        }
        assert!(
            out.matches("word").count() > 20,
            "many wrapped rows are drawn"
        );
    }

    #[tokio::test]
    async fn multi_line_prompts_keep_their_lines() {
        let mut app = app_with_items();
        app.edit_agent_prompt("first line\nsecond line\n\nfourth".into());
        let out = render(&mut app, 100, 30);
        let rows: Vec<&str> = out.lines().collect();
        let at = |needle: &str| rows.iter().position(|l| l.contains(needle)).unwrap();
        assert_eq!(at("second line"), at("first line") + 1);
        assert_eq!(at("fourth"), at("second line") + 2);
    }

    fn agent_for(prompt: &str, state: State) -> Agent {
        let origin = Origin {
            item_id: "id1".into(),
            repo: "tool".into(),
            repo_full: "o/tool".into(),
            number: 1,
            is_pr: true,
            url: "https://github.com/o/tool/pull/1".into(),
        };
        let mut a = Agent::new(
            format!("run-{prompt}"),
            "codex".into(),
            prompt.into(),
            origin,
            "/tmp/run.log".into(),
            agents::now_secs(),
        );
        a.state = state;
        if state != State::Running {
            a.finished_at = Some(agents::now_secs());
        }
        a
    }

    #[tokio::test]
    async fn a_running_agent_has_its_own_page_that_names_its_pr() {
        let mut app = app_with_detail(&sample_diff(2));
        app.agents
            .push(agent_for("rebase and fix checks", State::Running));
        let id = app.agents[0].id.clone();
        app.select_agent(id);
        let out = render(&mut app, 220, 40);
        assert!(out.contains("Agent · codex"));
        assert!(out.contains("running"));
        assert!(
            out.contains("you") && out.contains("rebase and fix checks"),
            "the prompt is the first message: {out}"
        );
        assert!(out.contains("1 running"), "header counts running agents");
        assert!(out.contains("── Linked"), "{out}");
        assert!(out.contains("tool#1"), "the page names the PR it works on");
    }

    #[tokio::test]
    async fn a_finished_agent_shows_its_reply_log_and_leftover_work() {
        let mut app = app_with_detail(&sample_diff(2));
        let mut a = agent_for("rebase", State::Done);
        a.summary = Some(
            "The rebase is stopped partway with one conflict in `CHANGELOG.md`.\n\n- keep both sections".into(),
        );
        a.kept_worktree = Some("/state/worktrees/w".into());
        a.prs.push("https://github.com/o/tool/pull/9".into());
        app.agents.push(a);
        let id = app.agents[0].id.clone();
        app.select_agent(id);
        let out = render(&mut app, 220, 50);
        assert!(out.contains("done, work left in a worktree"));
        assert!(out.contains("The rebase is stopped partway"));
        assert!(
            out.contains("• keep both sections"),
            "reply is rendered as markdown"
        );
        assert!(out.contains("log: /tmp/run.log"));
        assert!(out.contains("worktree kept: /state/worktrees/w"));
        assert!(
            out.contains("opened or mentioned: https://github.com/o/tool/pull/9"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn needs_input_and_failed_states_are_explained() {
        let mut app = app_with_detail(&sample_diff(2));
        let mut a = agent_for("x", State::Failed);
        a.error = Some("no local clone of o/r found".into());
        app.agents.push(a);
        let id = app.agents[0].id.clone();
        app.select_agent(id);
        let out = render(&mut app, 130, 40);
        assert!(out.contains("✗ ") && out.contains("failed"), "{out}");
        assert!(out.contains("no local clone of o/r found"));
        assert!(out.contains("the agent printed nothing"));

        app.agents[0].state = State::NeedsInput;
        app.agents[0].error = None;
        let out = render(&mut app, 130, 40);
        assert!(out.contains("waiting for you"), "{out}");
        assert!(
            out.contains("is waiting for your answer") && out.contains("Press Enter to reply"),
            "the reply bar says how to answer: {out}"
        );
    }

    #[tokio::test]
    async fn a_long_reply_opens_at_the_latest_and_scrolls_back_to_the_start() {
        let mut app = app_with_detail(&sample_diff(2));
        let mut a = agent_for("x", State::Done);
        a.summary = Some((0..60).map(|n| format!("line number {n}\n\n")).collect());
        app.agents.push(a);
        let id = app.agents[0].id.clone();
        app.select_agent(id);
        let out = render(&mut app, 130, 40);
        assert!(out.contains("line number 59"), "opens on the latest: {out}");
        assert!(!out.contains("line number 0\n"), "{out}");
        assert!(out.contains("latest"), "the title says it is at the end");
        app.detail_scroll = 0;
        let out = render(&mut app, 130, 40);
        assert!(out.contains("line number 0"), "{out}");
        assert!(!out.contains("line number 59"));
        assert!(out.contains("more"), "the title counts what is below");
    }

    #[tokio::test]
    async fn other_items_do_not_show_the_section() {
        let mut app = app_with_detail(&sample_diff(2));
        let mut a = agent_for("x", State::Running);
        a.origin.item_id = "some-other-pr".into();
        a.origin.url = "https://github.com/o/other/pull/5".into();
        app.agents.push(a);
        let out = render(&mut app, 130, 40);
        assert!(!out.contains("── Linked"), "nothing is linked to this PR");
    }

    #[tokio::test]
    async fn a_prs_details_list_the_agents_linked_to_it() {
        let mut app = app_with_detail(&sample_diff(2));
        let mut old = agent_for("first try", State::Done);
        old.started_at -= 500;
        old.report = Some("fixed the lint errors".into());
        app.agents.push(old);
        app.agents.push(agent_for("second try", State::Running));
        app.ensure_selection();
        let out = render(&mut app, 200, 50);
        assert!(out.contains("── Linked"), "{out}");
        assert!(out.contains("fixed the lint errors"), "{out}");
        assert!(out.contains("second try"));
        assert!(out.contains("cx"), "the CLI tag is shown");
    }

    fn demo_app() -> App {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, Arc::new(tokio::sync::Notify::new()));
        app.load_demo();
        app
    }

    #[tokio::test]
    async fn wide_terminals_show_the_all_columns_beside_the_list() {
        let mut app = demo_app();
        let out = render(&mut app, 235, 50);
        assert!(app.all_columns);
        for g in ["Needs input", "Ready for review", "Running", "Done"] {
            assert!(out.contains(g), "{g}");
        }
        assert!(out.contains("PRs") && out.contains("Agents 8 ?3"));
        assert!(out.contains("lumen-api#482"), "agent rows name their item");
        assert!(out.contains("→#479"), "an issue run shows the PR it opened");
    }

    #[tokio::test]
    async fn moving_through_agents_shows_their_pr_beside_them() {
        let mut app = demo_app();
        render(&mut app, 235, 50);
        app.update(crate::app::Msg::Term(
            ratatui::crossterm::event::Event::Key(ratatui::crossterm::event::KeyEvent::new(
                ratatui::crossterm::event::KeyCode::Char('2'),
                ratatui::crossterm::event::KeyModifiers::NONE,
            )),
        ));
        let out = render(&mut app, 235, 50);
        println!("{out}");
        assert!(
            out.contains("Agent · claude"),
            "the PR's agent section is shown"
        );
        assert!(out.contains("The rate limiter is keyed by API key today"));
    }

    #[tokio::test]
    async fn terminals_narrower_than_three_columns_show_only_the_focused_one() {
        let mut app = demo_app();
        let out = render(&mut app, 70, 40);
        assert!(!app.all_columns);
        assert!(!out.contains("Ready for review"), "the list has focus");
        app.pane = Pane::Agents;
        let out = render(&mut app, 70, 40);
        assert!(out.contains("Ready for review") && out.contains("Needs input"));
        app.pane = Pane::Detail;
        let out = render(&mut app, 70, 40);
        assert!(!out.contains("Ready for review"));
    }

    #[tokio::test]
    async fn three_columns_are_always_shown_and_the_details_are_open() {
        let mut app = demo_app();
        let out = render(&mut app, 150, 40);
        assert!(app.all_columns);
        assert!(out.contains("Agents ") && out.contains("lumen-api"));
        assert!(
            out.contains("── Agent ·") || out.contains("PR acme/"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn the_focused_column_has_the_bright_border() {
        let mut app = demo_app();
        render(&mut app, 150, 30);
        let color_at = |app: &mut App, x: u16| {
            let mut term = Terminal::new(TestBackend::new(150, 30)).unwrap();
            term.draw(|f| draw(f, app)).unwrap();
            term.backend().buffer()[(x, 1)].fg
        };
        let agents_x = 0;
        let list_x = app.lists[1].area.x - 1;
        let detail_x = app.detail_area.x;
        assert_eq!(color_at(&mut app, list_x), Color::Yellow);
        assert_ne!(color_at(&mut app, agents_x), Color::Yellow);
        app.pane = Pane::Detail;
        assert_eq!(color_at(&mut app, detail_x), Color::Yellow);
        assert_ne!(color_at(&mut app, list_x), Color::Yellow);
    }

    #[tokio::test]
    async fn an_imported_session_shows_its_conversation_in_the_details() {
        let mut app = demo_app();
        let mut a = agent_for("fix the build", State::NeedsInput);
        a.external = true;
        a.origin.item_id = String::new();
        a.origin.url = String::new();
        a.origin.number = 0;
        a.origin.repo = String::new();
        a.thread = vec![
            crate::agents::Turn {
                role: "user".into(),
                text: "please fix the build".into(),
            },
            crate::agents::Turn {
                role: "assistant".into(),
                text: "It fails on lint.\n\nShould I fix it or skip it?".into(),
            },
        ];
        a.id = "codex:zz".into();
        app.agents.push(a);
        app.pane = Pane::Agents;
        app.select_agent("codex:zz".into());
        let out = render(&mut app, 200, 40);
        assert!(out.contains("started outside pane"), "{out}");
        assert!(out.contains("please fix the build"));
        assert!(out.contains("Should I fix it or skip it?"));
        assert!(out.contains("you") && out.contains("codex"));
    }

    #[tokio::test]
    async fn linear_issues_show_their_identifier_and_team_group_beside_github_issues() {
        let mut app = app_with_items();
        let mut l = sample(1, "SCA", Ci::None);
        l.kind = Kind::Issue;
        l.id = "lin1".into();
        l.title = "Plan the quota rollout".into();
        l.repo = "SCA".into();
        l.repo_full = String::new();
        l.source = crate::gh::Source::Linear;
        l.ident = "SCA-2101".into();
        l.mine = true;
        app.issues = vec![l];
        app.issue_view = crate::triage::View::Team;
        app.set_pane(Pane::Issues);
        let out = render(&mut app, 100, 14);
        assert!(out.contains("SCA · Linear"), "{out}");
        assert!(
            out.contains("SCA-2101") && out.contains("Plan the quota rollout"),
            "{out}"
        );
        assert!(!out.contains("#1  "), "no GitHub-style number");
        app.open_goto();
        let out = render(&mut app, 120, 24);
        assert!(out.contains("SCA-2101"), "go-to names it by identifier too");
    }

    #[tokio::test]
    async fn the_focus_is_named_in_the_header_and_counts_show_what_is_hidden() {
        let mut app = demo_app();
        render(&mut app, 235, 40);
        app.set_pane(Pane::Agents);
        app.toggle_focus();
        let out = render(&mut app, 235, 40);
        assert!(out.contains("focus: claude"), "{out}");
        assert!(out.contains("z or esc shows everything"));
        assert!(out.contains("Agents 1/8"), "{out}");
        assert!(out.contains("PRs 1/16"), "{out}");
        assert!(out.contains("Issues 1/12"), "its Linear issue");
        app.toggle_focus();
        let out = render(&mut app, 235, 40);
        assert!(!out.contains("focus:") && out.contains("PRs 16"));
    }

    #[tokio::test]
    async fn a_focus_with_nothing_linked_in_a_column_says_so() {
        let mut app = app_with_items();
        let mut a = agent_for("alone", State::Done);
        a.origin.item_id = "unlisted".into();
        a.origin.url = "https://github.com/o/none/pull/1".into();
        app.agents.push(a);
        let id = app.agents[0].id.clone();
        app.select_agent(id);
        app.toggle_focus();
        let out = render(&mut app, 200, 20);
        assert!(out.contains("nothing linked"), "{out}");
        assert!(out.contains("PRs 0/3"), "{out}");
    }

    #[tokio::test]
    async fn help_lists_the_agent_keys() {
        let mut app = app_with_items();
        app.mode = Mode::Help;
        let out = render(&mut app, 120, 40);
        for k in [
            "new agent",
            "next agent that needs input",
            "talk: message the agent",
        ] {
            assert!(out.contains(k), "{k}");
        }
    }

    #[tokio::test]
    async fn stacked_prs_render_with_tree_connectors() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, Arc::new(tokio::sync::Notify::new()));
        let mut a = sample(1, "tool", Ci::Success);
        a.head = "base-work".into();
        a.base = "main".into();
        let mut b = sample(2, "tool", Ci::Success);
        b.head = "mid-work".into();
        b.base = "base-work".into();
        let mut c = sample(3, "tool", Ci::Success);
        c.head = "top-work".into();
        c.base = "mid-work".into();
        let mut d = sample(4, "tool", Ci::Success);
        d.head = "sibling".into();
        d.base = "base-work".into();
        app.update(crate::app::Msg::List(Ok(Snapshot {
            prs: vec![a, b, c, d],
            issues: vec![],
            rate_remaining: None,
        })));
        let out = render(&mut app, 200, 14);
        assert!(out.contains("├─"), "{out}");
        assert!(out.contains("│ └─"), "{out}");
        assert!(out.contains("└─"), "{out}");
        let line = |n: &str| out.lines().find(|l| l.contains(n)).unwrap().to_string();
        let col = |l: &str, needle: &str| l[..l.find(needle).unwrap()].chars().count();
        let (l1, l2, l3) = (
            line("feature number 1"),
            line("feature number 2"),
            line("feature number 3"),
        );
        assert!(col(&l1, "#1") < col(&l2, "#2"));
        assert!(col(&l2, "#2") < col(&l3, "#3"));
    }

    #[test]
    fn tree_prefix_counts_against_the_row_width() {
        let item = labeled(1, &["bug", "needs-review"]);
        for prefix in ["", "└─", "│ └─", "      └─"] {
            for width in [60usize, 80, 120] {
                let line = item_line(&item, false, width, true, None, prefix);
                assert!(
                    line.width() <= width,
                    "{prefix:?} at {width}: {}",
                    line.width()
                );
            }
        }
    }

    fn rabbit_thread(severity: &str, title: &str, resolved: bool) -> crate::gh::RabbitThread {
        crate::gh::RabbitThread {
            path: "src/lib.rs".into(),
            line: Some(10),
            resolved,
            outdated: false,
            severity: severity.into(),
            title: title.into(),
            url: format!("https://github.com/o/r/pull/1#discussion_{title}"),
        }
    }

    #[test]
    fn rows_show_open_coderabbit_threads_only() {
        let mut item = labeled(1, &["bug"]);
        item.rabbit = Some(crate::gh::Rabbit {
            unresolved: 3,
            total: 5,
            capped: false,
        });
        let text = |l: Line| {
            l.spans
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        let line = item_line(&item, false, 110, true, None, "");
        assert!(text(line.clone()).contains("CR 3"));
        assert!(line.width() <= 110);

        item.rabbit = Some(crate::gh::Rabbit {
            unresolved: 0,
            total: 5,
            capped: false,
        });
        assert!(!text(item_line(&item, false, 110, true, None, "")).contains("CR"));

        item.rabbit = Some(crate::gh::Rabbit {
            unresolved: 100,
            total: 100,
            capped: true,
        });
        assert!(text(item_line(&item, false, 110, true, None, "")).contains("CR 100+"));
        for width in [50usize, 70, 90] {
            assert!(item_line(&item, false, width, true, None, "└─").width() <= width);
        }
    }

    #[tokio::test]
    async fn detail_lists_coderabbit_threads_with_a_hint_and_clicks() {
        let mut app = app_with_detail(&sample_diff(2));
        app.prs[0].rabbit = Some(crate::gh::Rabbit {
            unresolved: 2,
            total: 4,
            capped: false,
        });
        {
            let d = app.details.get_mut("id1").unwrap();
            d.rabbit_threads = vec![
                rabbit_thread("Major", "Handle errors", false),
                rabbit_thread("Minor", "Rename the helper", false),
                rabbit_thread("Nitpick", "Fix the typo", true),
                rabbit_thread("Nitpick", "Trim whitespace", true),
            ];
        }
        let out = render(&mut app, 130, 60);
        assert!(out.contains("CodeRabbit"));
        assert!(out.contains("2 open"));
        assert!(out.contains("of 4"));
        assert!(out.contains("press t to have Claude work through them"));
        assert!(out.contains("Major"));
        assert!(out.contains("Handle errors"));
        assert!(out.contains("src/lib.rs:10"));
        assert!(out.contains("Fix the typo"));
        assert!(
            app.check_hits
                .iter()
                .any(|(_, u)| u.contains("Handle errors")),
            "threads are clickable"
        );
        let open_at = out.find("Handle errors").unwrap();
        let checks_at = out.find("Checks").unwrap();
        assert!(open_at < checks_at, "CodeRabbit sits above the checks");
    }

    #[tokio::test]
    async fn resolved_threads_are_collapsed_after_three() {
        let mut app = app_with_detail(&sample_diff(2));
        app.prs[0].rabbit = Some(crate::gh::Rabbit {
            unresolved: 0,
            total: 5,
            capped: false,
        });
        app.details.get_mut("id1").unwrap().rabbit_threads = (0..5)
            .map(|n| rabbit_thread("Minor", &format!("done-{n}"), true))
            .collect();
        let out = render(&mut app, 130, 60);
        assert!(out.contains("all resolved"));
        assert!(out.contains("+2 more resolved"));
        assert!(!out.contains("press t"));
    }

    #[tokio::test]
    async fn badge_and_footer_hint_appear_only_with_open_threads() {
        let mut app = app_with_detail(&sample_diff(2));
        let out = render(&mut app, 130, 40);
        assert!(!out.contains("CodeRabbit"));
        assert!(!out.contains("coderabbit"));
        app.prs[0].rabbit = Some(crate::gh::Rabbit {
            unresolved: 2,
            total: 2,
            capped: false,
        });
        let out = render(&mut app, 130, 40);
        assert!(out.contains("CodeRabbit 2 open"));
        assert!(out.contains("t coderabbit"));
    }

    #[tokio::test]
    async fn the_prompt_editor_keeps_its_hint_at_any_width() {
        for width in [60u16, 90, 130] {
            let mut app = app_with_items();
            app.edit_agent_prompt("word ".repeat(80));
            let out = render(&mut app, width, 14);
            assert!(
                out.contains("esc cancel") || out.contains("enter run"),
                "{width}: {out}"
            );
        }
    }

    fn footer(app: &mut App, width: u16) -> String {
        let out = render(app, width, 12);
        out.lines().last().unwrap().to_string()
    }

    fn fetched_app() -> App {
        let mut app = app_with_items();
        app.update(crate::app::Msg::Loading);
        app.update(crate::app::Msg::List(Ok(Snapshot {
            prs: vec![sample(1, "tool", Ci::Success)],
            issues: vec![],
            rate_remaining: Some(4000),
        })));
        app
    }

    #[test]
    fn ages_switch_to_days_after_two_days() {
        assert_eq!(short_age(30), "30s");
        assert_eq!(short_age(600), "10m");
        assert_eq!(short_age(3600 * 47), "47h");
        assert_eq!(short_age(3600 * 48), "2d");
        assert_eq!(short_age(4108 * 3600), "171d");
    }

    #[test]
    fn short_durations_are_coarse() {
        assert_eq!(short_duration(0), "0s");
        assert_eq!(short_duration(78), "78s");
        assert_eq!(short_duration(99), "99s");
        assert_eq!(short_duration(100), "1m");
        assert_eq!(short_duration(150), "2m");
        assert_eq!(short_duration(7200), "2h");
    }

    #[tokio::test]
    async fn footer_shows_data_age_and_time_to_next_refresh() {
        let mut app = fetched_app();
        let line = footer(&mut app, 130);
        assert!(line.contains("↻ 0s ago"), "{line}");
        assert!(
            line.contains("next in 89s") || line.contains("next in 90s"),
            "{line}"
        );
        assert!(
            line.trim_end().ends_with("next in 89s") || line.trim_end().ends_with("next in 90s")
        );
        assert!(line.contains("? help"), "hints stay: {line}");
    }

    #[tokio::test]
    async fn footer_shows_progress_while_refreshing() {
        let mut app = fetched_app();
        app.update(crate::app::Msg::Loading);
        app.update(crate::app::Msg::Progress(3, 12));
        let line = footer(&mut app, 130);
        assert!(line.contains("refreshing 3/12"), "{line}");
        assert!(!line.contains("↻"));
    }

    #[tokio::test]
    async fn footer_shows_failure_with_a_retry_countdown() {
        let mut app = fetched_app();
        app.update(crate::app::Msg::Loading);
        app.update(crate::app::Msg::List(Err("HTTP 502".into())));
        let line = footer(&mut app, 130);
        assert!(line.contains("refresh failed · retry in"), "{line}");
        let top = render(&mut app, 130, 12);
        assert!(top
            .lines()
            .next()
            .unwrap()
            .contains("fetch failed: HTTP 502"));
    }

    #[tokio::test]
    async fn demo_footer_says_there_is_no_refresh() {
        let mut app = fetched_app();
        app.demo = true;
        let line = footer(&mut app, 130);
        assert!(line.contains("demo data · no refresh"), "{line}");
    }

    #[tokio::test]
    async fn narrow_footers_drop_hints_before_the_refresh_timing() {
        for width in [50u16, 60, 80] {
            let mut app = fetched_app();
            let line = footer(&mut app, width);
            assert!(line.contains("↻"), "{width}: {line}");
            assert!(line.contains("? help"), "{width}: {line}");
            assert!(line.chars().count() <= width as usize);
        }
    }

    #[tokio::test]
    async fn refresh_timing_is_hidden_while_typing() {
        let mut app = fetched_app();
        app.mode = Mode::Filter;
        app.filters[1] = "abc".into();
        let line = footer(&mut app, 130);
        assert!(!line.contains("↻") && !line.contains("next in"), "{line}");
    }

    #[test]
    fn hints_are_dropped_least_important_first() {
        let pairs = [
            ("↑↓", "move"),
            ("←→", "pane"),
            ("o", "browser"),
            ("/", "filter"),
            ("?", "help"),
        ];
        let all = fit_hints(&pairs, 200);
        assert_eq!(all, pairs.to_vec());
        let some = fit_hints(&pairs, 25);
        assert!(some.contains(&("?", "help")) && some.contains(&("←→", "pane")));
        assert!(!some.contains(&("o", "browser")));
        assert!(fit_hints(&pairs, 3).is_empty());
    }

    #[tokio::test]
    async fn the_open_pane_does_not_flash_loading_or_lose_its_scroll_on_refresh() {
        let diff = sample_diff(80);
        let mut app = app_with_detail(&diff);
        app.demo = true;
        app.detail_scroll = 12;
        let before = render(&mut app, 130, 30);
        assert!(!before.contains("loading"));
        let scroll_before = app.detail_scroll;
        app.update(crate::app::Msg::Loading);
        app.update(crate::app::Msg::List(Ok(Snapshot {
            prs: vec![
                sample(1, "tool", Ci::Success),
                sample(2, "tool", Ci::Failure),
                sample(3, "engine", Ci::Pending),
            ],
            issues: vec![],
            rate_remaining: Some(4000),
        })));
        let during = render(&mut app, 130, 30);
        assert!(
            !during.contains("loading"),
            "stale details stay visible: {during}"
        );
        assert_eq!(app.detail_scroll, scroll_before, "scroll position is kept");
    }

    #[tokio::test]
    async fn footer_names_the_repo_being_refreshed_after_an_action() {
        let mut app = fetched_app();
        app.update(crate::app::Msg::RepoRefreshing("o/lumen-api".into()));
        let line = footer(&mut app, 140);
        assert!(line.contains("lumen-api"), "{line}");
        assert!(line.contains("↻"), "the normal timing stays: {line}");
        app.update(crate::app::Msg::RepoList(
            "o/lumen-api".into(),
            Ok(Snapshot::default()),
        ));
        assert!(!footer(&mut app, 140).contains("lumen-api"));
    }

    #[tokio::test]
    async fn detail_warns_when_the_base_has_no_open_pr() {
        let mut app = app_with_detail(&sample_diff(2));
        app.prs[0].base = "dead-branch".into();
        app.prs[0].head = "feature".into();
        let out = render(&mut app, 220, 40);
        assert!(out.contains("MERGE BLOCKED"), "{out}");
        assert!(out.contains("can't merge into `dead-branch`"));
        assert!(out.contains("retarget to main first"));
    }

    #[tokio::test]
    async fn detail_has_no_warning_for_a_normal_pr() {
        let mut app = app_with_detail(&sample_diff(2));
        let out = render(&mut app, 130, 40);
        assert!(!out.contains("MERGE BLOCKED"));
        assert!(!out.contains("can't merge"));
    }

    #[tokio::test]
    async fn footer_offers_the_draft_toggle_with_the_right_label() {
        let mut app = app_with_items();
        app.selected = Some("id3".into());
        let draft_row = footer(&mut app, 150);
        assert!(
            draft_row.contains("w ready"),
            "PR #3 is a draft: {draft_row}"
        );

        app.selected = Some("id1".into());
        let normal_row = footer(&mut app, 150);
        assert!(normal_row.contains("w draft"), "{normal_row}");
        assert!(!normal_row.contains("w ready"));
    }

    #[tokio::test]
    async fn no_draft_hint_on_issues_or_merged_prs() {
        let mut app = app_with_items();
        app.tab = Tab::Issues;
        assert!(!footer(&mut app, 150).contains("w draft"));
        let mut app = app_with_items();
        app.prs[0].gone = Some("MERGED".into());
        app.selected = Some("id1".into());
        assert!(!footer(&mut app, 150).contains("w draft"));
    }

    fn row_text(item: &Item, width: usize) -> String {
        item_line(item, false, width, true, None, "")
            .spans
            .iter()
            .map(|s| s.content.to_string())
            .collect()
    }

    fn issue_with(comments: u64) -> Item {
        let mut i = sample(1, "tool", Ci::None);
        i.kind = Kind::Issue;
        i.comments = comments;
        i
    }

    #[test]
    fn issue_rows_show_a_comment_count() {
        assert!(row_text(&issue_with(4), 100).contains("✎ 4"));
        assert!(row_text(&issue_with(99), 100).contains("✎ 99"));
        assert!(row_text(&issue_with(250), 100).contains("✎ 99+"));
    }

    #[test]
    fn no_comment_icon_without_comments_or_on_prs() {
        assert!(!row_text(&issue_with(0), 100).contains('✎'));
        let mut pr = sample(1, "tool", Ci::Success);
        pr.comments = 5;
        assert!(!row_text(&pr, 100).contains('✎'));
    }

    #[test]
    fn comment_count_fits_with_labels_and_threads_at_any_width() {
        let mut i = issue_with(12);
        i.labels = vec![
            Label {
                name: "bug".into(),
                rgb: (1, 2, 3),
            },
            Label {
                name: "help wanted".into(),
                rgb: (4, 5, 6),
            },
        ];
        i.rabbit = Some(crate::gh::Rabbit {
            unresolved: 2,
            total: 2,
            capped: false,
        });
        for width in [50usize, 60, 80, 120] {
            let line = item_line(&i, false, width, true, None, "");
            assert!(line.width() <= width, "{width}: {}", line.width());
        }
        let wide = row_text(&i, 120);
        assert!(wide.contains("✎ 12") && wide.contains("CR 2"));
    }

    #[tokio::test]
    async fn the_issues_tab_shows_the_counts() {
        let mut app = app_with_items();
        app.update(crate::app::Msg::List(Ok(Snapshot {
            prs: vec![],
            issues: vec![issue_with(3)],
            rate_remaining: None,
        })));
        app.set_pane(Pane::Issues);
        let out = render(&mut app, 100, 12);
        assert!(out.contains("✎ 3"), "{out}");
    }

    use crate::app::Msg;
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    fn press(app: &mut App, code: KeyCode) {
        app.update(Msg::Term(Event::Key(KeyEvent::new(
            code,
            KeyModifiers::NONE,
        ))));
    }

    fn talky_agent() -> Agent {
        let mut a = agent_for("fix the build", State::NeedsInput);
        a.external = true;
        a.session = Some("sess".into());
        a.thread = (0..12)
            .flat_map(|n| {
                [
                    crate::agents::Turn {
                        role: "user".into(),
                        text: format!("question number {n}"),
                    },
                    crate::agents::Turn {
                        role: "assistant".into(),
                        text: format!("answer number {n}\n\nwith a second paragraph"),
                    },
                ]
            })
            .collect();
        a
    }

    #[tokio::test]
    async fn the_whole_thread_is_shown_and_brackets_jump_between_messages() {
        let mut app = app_with_detail(&sample_diff(2));
        app.agents.push(talky_agent());
        let id = app.agents[0].id.clone();
        app.select_agent(id);
        let out = render(&mut app, 220, 40);
        assert!(
            out.contains("answer number 11"),
            "opens on the latest: {out}"
        );
        assert!(!out.contains("question number 0"));
        press(&mut app, KeyCode::Char('['));
        let a = render(&mut app, 220, 40);
        assert!(a.contains("24/24") || a.contains("23/24"), "{a}");
        app.detail_scroll = 0;
        let top = render(&mut app, 220, 40);
        assert!(top.contains("question number 0"), "{top}");
        press(&mut app, KeyCode::Char(']'));
        let next = render(&mut app, 220, 40);
        assert!(next.contains("2/24"), "] moves to the next message: {next}");
    }

    #[tokio::test]
    async fn ctrl_d_and_ctrl_u_scroll_the_thread_from_the_agents_column() {
        let mut app = app_with_detail(&sample_diff(2));
        app.agents.push(talky_agent());
        let id = app.agents[0].id.clone();
        app.select_agent(id);
        render(&mut app, 220, 40);
        let bottom = app.detail_scroll;
        assert!(bottom > 0);
        app.update(Msg::Term(Event::Key(KeyEvent::new(
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
        ))));
        render(&mut app, 220, 40);
        assert!(app.detail_scroll < bottom, "half a page up");
        app.update(Msg::Term(Event::Key(KeyEvent::new(
            KeyCode::Char('d'),
            KeyModifiers::CONTROL,
        ))));
        render(&mut app, 220, 40);
        assert_eq!(app.detail_scroll, bottom, "and back down");
    }

    #[tokio::test]
    async fn a_page_left_at_the_bottom_follows_new_messages_and_one_scrolled_up_stays() {
        let mut app = app_with_detail(&sample_diff(2));
        app.agents.push(talky_agent());
        let id = app.agents[0].id.clone();
        app.select_agent(id);
        render(&mut app, 220, 40);
        app.agents[0].thread.push(crate::agents::Turn {
            role: "assistant".into(),
            text: "a brand new reply".into(),
        });
        app.agents[0].started_at += 1;
        let out = render(&mut app, 220, 40);
        assert!(out.contains("a brand new reply"), "follows: {out}");
        app.detail_scroll = 3;
        render(&mut app, 220, 40);
        app.agents[0].thread.push(crate::agents::Turn {
            role: "assistant".into(),
            text: "another newer reply".into(),
        });
        app.agents[0].started_at += 1;
        let out = render(&mut app, 220, 40);
        assert!(!out.contains("another newer reply"), "does not jump: {out}");
        assert_eq!(app.detail_scroll, 3);
    }

    #[tokio::test]
    async fn the_reply_bar_explains_every_state_and_enter_on_the_page_replies_to_that_agent() {
        let mut app = app_with_detail(&sample_diff(2));
        let mut a = talky_agent();
        a.state = State::Done;
        app.cfg.agents.insert(
            "codex".into(),
            crate::config::AgentCmd {
                command: vec!["codex".into()],
                resume: Some(vec!["codex".into(), "{session}".into(), "{prompt}".into()]),
            },
        );
        app.agents.push(a);
        let id = app.agents[0].id.clone();
        app.select_agent(id);
        let out = render(&mut app, 220, 40);
        assert!(
            out.contains("Reply to codex") && out.contains("Press Enter"),
            "{out}"
        );
        app.agents[0].state = State::Running;
        let out = render(&mut app, 220, 40);
        assert!(out.contains("you can reply when it finishes"), "{out}");
        app.agents[0].state = State::Done;
        app.set_pane(Pane::Detail);
        press(&mut app, KeyCode::Enter);
        let Mode::Compose(c) = &app.mode else {
            panic!("Enter on the page opens the reply editor");
        };
        assert!(c.title.contains("codex"), "{}", c.title);
        let (who, text) = c.quote.clone().expect("the last reply is quoted");
        assert_eq!(who, "codex");
        assert!(text.contains("answer number 11"));
        let out = render(&mut app, 220, 50);
        assert!(
            out.contains("codex said") && out.contains("answer number 11"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn clicking_the_reply_bar_opens_the_editor() {
        let mut app = app_with_detail(&sample_diff(2));
        let mut a = talky_agent();
        a.state = State::Done;
        app.cfg.agents.insert(
            "codex".into(),
            crate::config::AgentCmd {
                command: vec!["codex".into()],
                resume: Some(vec!["codex".into(), "{session}".into(), "{prompt}".into()]),
            },
        );
        app.agents.push(a);
        let id = app.agents[0].id.clone();
        app.select_agent(id);
        render(&mut app, 220, 40);
        let r = app.reply_area;
        assert!(r.height > 0);
        app.update(Msg::Term(Event::Mouse(
            ratatui::crossterm::event::MouseEvent {
                kind: ratatui::crossterm::event::MouseEventKind::Down(
                    ratatui::crossterm::event::MouseButton::Left,
                ),
                column: r.x + 3,
                row: r.y + 1,
                modifiers: KeyModifiers::NONE,
            },
        )));
        assert!(matches!(app.mode, Mode::Compose(_)));
    }
}
