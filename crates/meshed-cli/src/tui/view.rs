//! Render only the safe projection from status::snapshot. No transport or terminal ownership here.
use crate::{
    brand::MARK,
    status::{age, backup_summary, destination_label},
};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Stylize},
    text::{Line, Span},
};
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

type Row = Line<'static>;

pub(super) struct View {
    color: bool,
    unicode: bool,
    data: Value,
    current: usize,
    detail: bool,
    help: bool,
    scroll: usize,
    page: usize,
}

fn items(list: &Value) -> &[Value] {
    list.as_array().map_or(&[], Vec::as_slice)
}

fn text(field: &Value) -> &str {
    field.as_str().unwrap_or_default()
}

fn label(field: &Value) -> String {
    let mut name = text(field).to_string();
    if let Some(first) = name.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    name
}

fn name(repo: &Value) -> &str {
    repo["backup"]["label"]
        .as_str()
        .unwrap_or_else(|| text(&repo["id"]))
}

fn delivery_label(repo: &Value) -> String {
    if repo["backup"].is_object() && repo["state"] == "synchronized" {
        "Verified".into()
    } else {
        label(&repo["state"])
    }
}

fn attention(repo: &Value) -> bool {
    match text(&repo["state"]) {
        "partial" | "blocked" => true,
        "unavailable" => items(&repo["destinations"]).iter().any(|d| {
            d["enabled"] == true && matches!(text(&d["latest_result"]), "blocked" | "failed")
        }),
        _ => false,
    }
}

impl View {
    pub(super) fn new(color: bool, unicode: bool) -> Self {
        Self {
            color,
            unicode,
            data: Value::Null,
            current: 0,
            detail: false,
            help: false,
            scroll: 0,
            page: 1,
        }
    }

    pub(super) fn update(&mut self, data: Value) {
        let new = items(&data["repositories"]);
        let previous = &self.data["repositories"][self.current]["id"];
        if let Some(index) = new.iter().position(|row| row["id"] == *previous) {
            self.current = index;
        } else {
            self.current = self.current.min(new.len().saturating_sub(1));
            self.scroll = 0;
            if new.is_empty() {
                self.detail = false;
            }
        }
        self.data = data;
    }

    pub(super) fn stale(&mut self) {
        self.data["connected"] = false.into();
    }

    pub(super) fn key(&mut self, code: KeyCode) {
        let total = items(&self.data["repositories"]).len();
        let paging = self.help || self.detail;
        match code {
            KeyCode::Char('?') => self.help = !self.help,
            KeyCode::Esc if self.help => self.help = false,
            KeyCode::Esc => self.detail = false,
            KeyCode::Home if paging => self.scroll = 0,
            KeyCode::End if paging => self.scroll = usize::MAX,
            KeyCode::PageUp if paging => self.scroll = self.scroll.saturating_sub(self.page),
            KeyCode::PageDown if paging => self.scroll = self.scroll.saturating_add(self.page),
            _ if self.help || total == 0 => return,
            KeyCode::Enter => self.detail = true,
            KeyCode::Up | KeyCode::Char('k') => self.current = (self.current + total - 1) % total,
            KeyCode::Down | KeyCode::Char('j') => self.current = (self.current + 1) % total,
            KeyCode::PageUp => self.current = self.current.saturating_sub(self.page),
            KeyCode::PageDown => self.current = (self.current + self.page).min(total - 1),
            KeyCode::Home => self.current = 0,
            KeyCode::End => self.current = total - 1,
            _ => return,
        }
        if !paging
            || !matches!(
                code,
                KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End
            )
        {
            self.scroll = 0;
        }
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, now: OffsetDateTime) {
        let area = frame.area();
        let height = usize::from(area.height);
        let margin = match area.width {
            96.. => 3,
            60.. => 2,
            40.. => 1,
            _ => 0,
        };
        let width = usize::from(area.width - margin * 2);
        let repos = items(&self.data["repositories"]);
        let online = self.data["connected"] == true;
        let accent = if self.color {
            let (r, g, b) = crate::brand::accent();
            Color::Rgb(r, g, b)
        } else {
            Color::Reset
        };
        let ui = Layout {
            width,
            unicode: self.unicode,
            now,
            accent,
        };
        if width < 24 || height < 5 {
            let notice = if !online || repos.get(self.current).is_some_and(|r| r["stale"] == true) {
                "Stale | q Quit"
            } else {
                "Resize to 24x5 | q Quit"
            };
            frame.render_widget(notice, area);
            return;
        }
        let mut lines = ui.header(online, repos, height);
        let rule = usize::from(height >= 12);
        let available = height - lines.len() - 1 - rule;
        let mut meta = if online {
            format!("Snapshot {}", text(&self.data["sequence"]))
        } else {
            "Stale".into()
        };
        let mut body = Vec::new();
        if self.help {
            body = ui.shortcuts();
        } else if let Some(repo) = repos.get(self.current) {
            if repo["stale"] == true {
                meta = "Stale".into();
            }
            if self.detail {
                body = ui.destinations(repo, true, !online);
            } else {
                self.page = ui.dashboard(&mut body, repos, self.current, available, !online);
            }
        } else {
            ui.wrap(
                &mut body,
                if online {
                    "No registered repositories"
                } else {
                    "Waiting for fresh status"
                },
            );
        }
        if self.detail || self.help {
            self.page = available;
            self.scroll = self.scroll.min(body.len().saturating_sub(available));
            if body.len() > available {
                let pages = format!(
                    "PgUp/PgDn {}-{} / {}",
                    self.scroll + 1,
                    self.scroll + available,
                    body.len()
                );
                meta = if meta == "Stale" {
                    format!("Stale {pages}")
                } else {
                    pages
                };
            }
        }
        lines.extend(body.into_iter().skip(self.scroll).take(available));
        lines.resize(height - 1 - rule, Line::default());
        if rule != 0 {
            lines.push(Line::from(ui.rule().repeat(width)).fg(accent));
        }
        lines.push(ui.footer(self.detail, self.help, &meta).fg(accent));
        for (i, line) in lines.into_iter().enumerate() {
            frame.render_widget(
                line,
                Rect::new(area.x + margin, area.y + i as u16, width as u16, 1),
            );
        }
    }
}

struct Layout {
    accent: Color,
    width: usize,
    unicode: bool,
    now: OffsetDateTime,
}

// The projection only accepts printable labels and allowlisted reasons.
fn fit(s: &str, width: usize) -> String {
    if s.chars().count() > width {
        format!(
            "{}~",
            s.chars().take(width.saturating_sub(1)).collect::<String>()
        )
    } else {
        format!("{s:<width$}")
    }
}

impl Layout {
    fn wide(&self) -> bool {
        self.width >= 72
    }
    fn rule(&self) -> &'static str {
        if self.unicode { "─" } else { "-" }
    }
    fn dash(&self) -> &'static str {
        if self.unicode { "—" } else { "-" }
    }

    fn pair(&self, left: &str, right: &str) -> Row {
        let space = self.width.saturating_sub(right.chars().count());
        if space < 2 {
            return right.to_owned().into();
        }
        format!("{} {right}", fit(left, space - 1)).into()
    }

    fn rail(&self, title: &str, note: &str) -> Row {
        let space = self.width - note.chars().count().min(self.width - 4) - 2;
        let title = fit(title, space.min(title.chars().count()));
        let rule = self.rule().repeat(space - title.chars().count());
        Line::from(vec![
            Span::raw(title).bold(),
            Span::raw(format!(" {rule} {note}")).fg(self.accent),
        ])
    }

    fn header(&self, online: bool, repos: &[Value], height: usize) -> Vec<Row> {
        let connection = match (online, self.unicode) {
            (true, true) => "● Connected",
            (true, false) => "Connected",
            (false, true) => "○ Disconnected",
            (false, false) => "Disconnected",
        };
        let mut lines = Vec::new();
        if self.wide() && height >= 16 {
            if height >= 22 {
                lines.push(Line::default());
            }
            let issues = repos.iter().filter(|r| attention(r)).count();
            let dot = if self.unicode { "·" } else { "|" };
            let summary = if online {
                let noun = if repos.iter().any(|r| r["backup"].is_object()) {
                    if repos.len() == 1 {
                        "source"
                    } else {
                        "sources"
                    }
                } else if repos.len() == 1 {
                    "repository"
                } else {
                    "repositories"
                };
                let verb = if issues == 1 { "needs" } else { "need" };
                format!("{} {noun} {dot} {issues} {verb} attention", repos.len())
            } else {
                format!("Last known status {dot} Stale")
            };
            let sub = if online {
                "Read-only"
            } else if self.unicode {
                "Reconnecting…"
            } else {
                "Reconnecting..."
            };
            for (i, mark) in MARK.iter().enumerate() {
                let (left, right) = match i {
                    0 => ("Mesh", connection),
                    1 => (summary.as_str(), sub),
                    _ => ("", ""),
                };
                let glyph = Span::raw(if self.unicode {
                    *mark
                } else {
                    ["o-----o", " \\   / ", "   o   "][i]
                });
                let glyph = glyph.fg(self.accent);
                let content = format!(
                    "  {:<w$}{right}",
                    left,
                    w = self.width - 9 - right.chars().count()
                );
                let content = Span::raw(content);
                lines.push(Line::from(vec![
                    glyph,
                    if i == 0 {
                        content.bold()
                    } else {
                        content.fg(self.accent)
                    },
                ]));
            }
            lines.push(Line::default());
            if !online && !repos.is_empty() {
                lines.push(format!("| Stale {dot} Showing the last known results.").into());
            }
        } else {
            let brand = match (online, self.unicode, self.width) {
                (false, _, 0..=28) => "Stale",
                (false, true, _) => "∵ Mesh · Stale",
                (false, false, _) => "Mesh | Stale",
                (true, true, _) => "∵ Mesh",
                (true, false, _) => "Mesh",
            };
            lines.push(self.pair(brand, connection).bold());
        }
        lines
    }

    fn footer(&self, detail: bool, help: bool, meta: &str) -> Row {
        let arrows = if self.unicode { "↑↓" } else { "jk" };
        let enter = if self.unicode { "↵" } else { "Enter" };
        let keys = if help {
            "Esc Back".to_string()
        } else if detail {
            format!("Esc Back  {arrows} Repository  ? Keys  q Quit")
        } else {
            format!("{arrows} Select  {enter} Details  ? Keys  q Quit")
        };
        if keys.chars().count() + meta.len() < self.width {
            return self.pair(&keys, meta);
        }
        if meta.starts_with("Snapshot") && keys.chars().count() <= self.width {
            return keys.into();
        }
        let short = if detail || help {
            "Esc ? q"
        } else {
            "jk Enter ? q"
        };
        let meta = if short.len() + meta.len() < self.width {
            meta
        } else if meta.starts_with("Stale") {
            "Stale"
        } else if meta.starts_with("Pg") {
            "PgUp/PgDn"
        } else {
            ""
        };
        self.pair(short, meta)
    }

    fn shortcuts(&self) -> Vec<Row> {
        let mut rows = vec![self.rail("Keyboard shortcuts", "")];
        for (key, action) in [
            (
                if self.unicode {
                    "↑ ↓   j k"
                } else {
                    "Up Down j k"
                },
                "Select a repository",
            ),
            ("Enter", "Open repository details"),
            ("Esc", "Go back"),
            ("?", "Toggle these shortcuts"),
            ("PgUp PgDn", "Scroll a page"),
            ("Home End", "Go to first or last"),
            ("q   Ctrl+C", "Close Mesh and leave sync running"),
        ] {
            if self.width >= 18 + action.len() {
                rows.push(format!("  {key:<16}{action}").into());
            } else {
                self.wrap(&mut rows, &format!("{key}  {action}"));
            }
        }
        rows
    }

    fn wrap(&self, rows: &mut Vec<Row>, text: &str) {
        let mut rest = text;
        while rest.chars().count() > self.width {
            let (limit, _) = rest.char_indices().nth(self.width).unwrap();
            let end = rest[..limit].rfind(' ').filter(|n| *n > 0).unwrap_or(limit);
            rows.push(rest[..end].to_owned().into());
            rest = rest[end..].trim_start();
        }
        rows.push(rest.to_owned().into());
    }

    fn columns(&self, prefix: &str, name: &str, phase: &str, verified: &str, state: &str) -> Row {
        let mut row = fit(prefix, if self.wide() { 3 } else { 2 });
        let last = if self.wide() {
            (self.width / 4 - 3).max(16)
        } else if self.width >= 42 {
            16
        } else {
            14
        };
        let phase_w = if self.wide() {
            self.width * 23 / 100
        } else if self.width >= 36 {
            12
        } else {
            0
        };
        let verified_w = if self.wide() {
            self.width * 22 / 100
        } else {
            0
        };
        let name_w = self.width - row.chars().count() - last - phase_w - verified_w;
        for (value, width) in [(name, name_w), (phase, phase_w), (verified, verified_w)] {
            if width > 0 {
                row.push_str(&fit(value, width - 1));
                row.push(' ');
            }
        }
        row.push_str(&fit(state, last));
        row.into()
    }

    fn repository(&self, repo: &Value, selected: bool, offline: bool) -> Row {
        let state = text(&repo["state"]);
        let pointer = match (selected, self.unicode) {
            (true, true) => "›",
            (true, false) => ">",
            _ => "",
        };
        let stale = repo["stale"] == true;
        let symbol = match (state, self.unicode) {
            ("synchronized", true) => "✓",
            ("synchronized", false) => "+",
            ("blocked", true) => "×",
            ("blocked", false) => "x",
            ("partial", _) => "!",
            ("running", _) => "~",
            ("paused", _) => "=",
            ("pending", _) => "...",
            _ => "?",
        };
        let delivery = if stale && !offline {
            "Stale".into()
        } else if self.width >= 42 {
            format!("{symbol}  {}", delivery_label(repo))
        } else {
            delivery_label(repo)
        };
        let mut count = self.dash().to_owned();
        if !offline && !stale && matches!(state, "partial" | "blocked" | "synchronized") {
            let enabled = items(&repo["destinations"])
                .iter()
                .filter(|d| d["enabled"] == true);
            let total = enabled.clone().count();
            let verified = enabled
                .filter(|d| {
                    d["latest_result"] == "delivered"
                        && d["last_result"] != true
                        && d["stale"] != true
                })
                .count();
            if total > 0 {
                count = format!("{verified} / {total}");
            }
        }
        let row = self.columns(
            pointer,
            name(repo),
            &label(&repo["phase"]),
            &count,
            &delivery,
        );
        if !selected {
            row
        } else if self.accent == Color::Reset {
            row.bold().reversed()
        } else {
            row.bold()
                .fg(Color::Rgb(10, 10, 12))
                .bg(Color::Rgb(154, 154, 162))
        }
    }

    fn dashboard(
        &self,
        rows: &mut Vec<Row>,
        repos: &[Value],
        current: usize,
        available: usize,
        offline: bool,
    ) -> usize {
        rows.push(self.rail(
            if repos.iter().any(|r| r["backup"].is_object()) {
                "Sources"
            } else {
                "Repositories"
            },
            &format!("{} / {}", current + 1, repos.len()),
        ));
        if available >= 4 {
            rows.push(
                self.columns("", "Name", "Phase", "Verified", "Delivery")
                    .fg(self.accent),
            );
        }
        let room = available - rows.len();
        let repo = &repos[current];
        let destinations = self.destinations(repo, false, offline);
        let reserved = destinations
            .len()
            .min(room.saturating_sub(1))
            .min(room.div_ceil(2));
        let page = repos.len().min(room - reserved);
        let start = current.saturating_sub(page / 2).min(repos.len() - page);
        for (i, r) in repos[start..start + page].iter().enumerate() {
            rows.push(self.repository(r, start + i == current, offline));
        }
        if rows.len() + destinations.len() < available {
            rows.push(Line::default());
        }
        rows.extend(destinations);
        page
    }

    fn destinations(&self, repo: &Value, detail: bool, offline: bool) -> Vec<Row> {
        let mut rows = Vec::new();
        let id = name(repo);
        let backup = repo["backup"].is_object();
        let state = text(&repo["state"]);
        let stale = offline || repo["stale"] == true;
        let note = if stale {
            "Stale"
        } else if backup {
            "File backup"
        } else if self.wide() {
            "Local changes unknown"
        } else {
            "Changes unknown"
        };
        let title = format!("{id} / Destinations");
        if title.len() + note.len() + 2 <= self.width {
            rows.push(self.rail(&title, note));
        } else {
            if detail {
                self.wrap(&mut rows, id);
            }
            if self.width >= 29 {
                rows.push(self.rail("Destinations", note));
            } else {
                rows.push(note.into());
            }
        }
        if backup {
            self.wrap(&mut rows, &backup_summary(&repo["backup"], self.now));
            if detail && name(repo) != text(&repo["id"]) {
                self.wrap(&mut rows, &format!("Source ID  {}", text(&repo["id"])));
            }
        }
        if detail {
            let phase = label(&repo["phase"]);
            let delivery = delivery_label(repo);
            if self.wide() {
                rows.push(Line::default());
                rows.push(
                    Line::from(format!("{:<w$}Delivery", "Phase", w = self.width / 2))
                        .fg(self.accent),
                );
                rows.push(format!("{phase:<w$}{delivery}", w = self.width / 2).into());
                rows.push(Line::default());
            } else {
                rows.push(format!("Phase     {phase}").into());
                rows.push(format!("Delivery  {delivery}").into());
                if !stale && !backup {
                    rows.push("Local changes unknown".into());
                }
            }
        }
        if self.wide() {
            rows.push(
                self.columns(
                    "",
                    "Destination",
                    "Status",
                    "Last verified",
                    if state == "running" {
                        "Delivery"
                    } else {
                        "Reason"
                    },
                )
                .fg(self.accent),
            );
        }
        let targets = items(&repo["destinations"]);
        if targets.is_empty() {
            rows.push("No destinations".into());
        }
        for d in targets {
            self.destination(&mut rows, d, detail, stale);
        }
        if detail {
            rows.push(Line::default());
            if stale {
                self.wrap(
                    &mut rows,
                    "Last known results only. Waiting for a fresh snapshot.",
                );
            } else if matches!(state, "partial" | "blocked")
                && let Some(problem) = targets
                    .iter()
                    .find(|d| d["enabled"] == true && d["reason"].is_string())
            {
                let mut note = format!(
                    "{} · {}",
                    destination_label(problem),
                    text(&problem["reason"])
                );
                if !self.unicode {
                    note = note.replace('·', "|");
                }
                if let Some(t) = timestamp(problem) {
                    note.push_str(&format!(". Last verified {}.", relative(t, self.now)));
                }
                self.wrap(&mut rows, &note);
            } else if state == "running" {
                self.wrap(
                    &mut rows,
                    "Delivery is in progress. Previous results are shown until verification.",
                );
            } else if state == "pending" && !backup {
                self.wrap(&mut rows, "Delivery pending. Local changes unknown.");
            } else if state == "synchronized"
                && let Some(oldest) = targets
                    .iter()
                    .filter(|d| d["enabled"] == true)
                    .map(timestamp)
                    .collect::<Option<Vec<_>>>()
                    .and_then(|times| times.into_iter().min())
            {
                self.wrap(
                    &mut rows,
                    &format!("Verified {}", relative(oldest, self.now)),
                );
            }
        }
        rows
    }

    fn destination(&self, rows: &mut Vec<Row>, d: &Value, detail: bool, stale: bool) {
        let name = destination_label(d);
        let name = name.as_str();
        let outcome = match text(&d["latest_result"]) {
            "delivered" if d["role"].is_string() => "Verified",
            "delivered" => "Synchronized",
            "not_attempted" => "Not attempted",
            "blocked" => "Blocked",
            "failed" => "Failed",
            _ => "Unavailable",
        };
        let disabled = d["enabled"] == false;
        let previous = d["last_result"] == true
            || (stale && d["role"].is_string() && d["latest_result"] == "delivered");
        let status = if disabled {
            "Disabled"
        } else if previous {
            "Last result"
        } else {
            outcome
        };
        let reason = d["reason"].as_str().unwrap_or(if previous && !disabled {
            outcome
        } else {
            self.dash()
        });
        let time = timestamp(d);
        let verified = time.map(|t| relative(t, self.now)).unwrap_or_else(|| {
            if d["has_verification"] == true {
                "Verification time unavailable"
            } else if disabled {
                self.dash()
            } else {
                "No verified delivery"
            }
            .into()
        });
        let fits = self.wide() && name.len() < self.width * 30 / 100;
        let error = matches!(outcome, "Failed" | "Blocked");
        if fits {
            let long_time = verified.len() >= self.width * 22 / 100;
            let long_reason = reason.len() > (self.width / 4 - 3).max(16);
            rows.push(self.columns(
                if error { "!" } else { "" },
                name,
                status,
                if long_time { self.dash() } else { &verified },
                if long_reason { self.dash() } else { reason },
            ));
            if long_time {
                if time.is_some() {
                    self.wrap(rows, &format!("  Last verified  {verified}"));
                } else {
                    self.wrap(rows, &format!("  {verified}"));
                }
            }
            if long_reason {
                self.wrap(rows, &format!("  {reason}"));
            }
        } else {
            if name.len() + status.len() + 1 > self.width && detail {
                self.wrap(rows, name);
                rows.push(status.into());
            } else {
                rows.push(self.pair(name, status));
            }
            let age = if time.is_some() {
                format!("Last verified {verified}")
            } else {
                verified
            };
            if reason == self.dash() {
                self.wrap(rows, &age);
            } else if age.len() + reason.len() < self.width {
                rows.push(self.pair(&age, reason));
            } else {
                self.wrap(rows, &age);
                self.wrap(rows, reason);
            }
        }
        if previous && (error || disabled) {
            self.wrap(rows, &format!("Last result  {outcome}"));
        }
        if detail
            && let Some(t) = time
            && t <= self.now
        {
            self.wrap(rows, &format!("  Last verified  {}", exact(t)));
        }
        if let Some(id) = d["last_verified_version"].as_str() {
            self.wrap(rows, &format!("  Last verified version {id}"));
        }
        if detail && (stale || d["stale"] == true) {
            rows.push("  Stale".into());
        }
    }
}

fn timestamp(d: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(d["last_verified_at"].as_str()?, &Rfc3339).ok()
}

fn relative(t: OffsetDateTime, now: OffsetDateTime) -> String {
    if t > now { exact(t) } else { age(t, now) }
}

fn exact(t: OffsetDateTime) -> String {
    format!(
        "{:02} {:.3} {}  {:02}:{:02} UTC",
        t.day(),
        t.month().to_string(),
        t.year(),
        t.hour(),
        t.minute()
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use serde_json::json;

    fn now() -> OffsetDateTime {
        OffsetDateTime::parse("2026-12-24T12:44:00Z", &Rfc3339).unwrap()
    }

    fn preview() -> Value {
        let target = |id: &str, result: &str, time: &str| {
            json!({
                "target_id": id, "enabled": true, "latest_result": result,
                "reason": (result=="failed").then_some("Push rejected"),
                "last_verified_at": format!("2026-12-24T{time}:00Z"),
                "binding": {"fingerprint":"private"}
            })
        };
        let snapshot = serde_json::from_value(json!({
            "sequence":248, "registry_revision":42, "aggregate":"partial", "paused":false,
            "repositories":[
                {"repository_id":"brain","phase":"idle","state":"partial","destinations":[
                    target("origin","delivered","12:42"), target("mirror","failed","09:44")]},
                {"repository_id":"shards","phase":"pushing","state":"running","destinations":[
                    target("origin","delivered","12:32"), target("mirror","delivered","12:32")]},
                {"repository_id":"indexed","phase":"idle","state":"blocked","destinations":[
                    target("origin","blocked","12:40"), target("mirror","blocked","12:39")]},
                {"repository_id":"mesh","phase":"idle","state":"synchronized","destinations":[
                    target("origin","delivered","12:43"), target("mirror","delivered","12:43")]}
            ]
        }))
        .unwrap();
        crate::status::snapshot(Some(&snapshot), true, None)
            .unwrap()
            .data
    }

    fn render(view: &mut View, width: u16, height: u16, at: OffsetDateTime) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| view.draw(frame, at)).unwrap();
        let cells = terminal.backend().buffer().content();
        if !view.color {
            assert!(
                cells
                    .iter()
                    .all(|c| c.fg == Color::Reset && c.bg == Color::Reset)
            );
        }
        let text = cells
            .chunks(width as usize)
            .map(|row| {
                row.iter()
                    .map(|c| c.symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !view.unicode {
            assert!(text.is_ascii());
        }
        if std::env::var_os("MESH_TEST_DUMP").is_some() {
            println!("\n{width}x{height}\n{text}");
        }
        text
    }

    #[test]
    fn preview_cells_and_local_age_ticks() {
        let mut view = View::new(true, true);
        view.update(preview());
        let wide = render(&mut view, 100, 24, now());
        for expected in [
            crate::brand::MARK[0],
            "4 repositories · 2 need attention",
            "Connected",
            "Read-only",
            "Repositories",
            "1 / 4",
            "Name",
            "Phase",
            "Verified",
            "Delivery",
            "›  brain",
            "1 / 2",
            "!  Partial",
            "×  Blocked",
            "~  Running",
            "✓  Synchronized",
            "brain / Destinations",
            "Local changes unknown",
            "Last verified",
            "mirror",
            "Failed",
            "3h ago",
            "Push rejected",
            "2m ago",
            "Snapshot 248",
            "Quit",
        ] {
            assert!(wide.contains(expected), "{expected}\n{wide}");
        }
        assert!(!wide.contains("private"));
        let compact = render(&mut view, 48, 18, now() + time::Duration::minutes(1));
        assert!(compact.contains("∵ Mesh") && compact.contains("Changes unknown"));
        assert!(!compact.contains("Verified"));
        assert!(compact.contains("Last verified 3m ago") && compact.contains("Push rejected"));
        view.key(KeyCode::Enter);
        let detail = render(&mut view, 100, 24, now());
        assert!(detail.contains("24 Dec 2026  09:44 UTC") && detail.contains("Esc Back"));
        view.key(KeyCode::Char('?'));
        assert!(render(&mut view, 80, 18, now()).contains("Close Mesh and leave sync running"));
        view.key(KeyCode::Esc);
        assert!(render(&mut view, 80, 18, now()).contains("09:44 UTC"));
        view.key(KeyCode::Esc);
        assert!(render(&mut view, 80, 18, now()).contains("Repositories"));
    }

    #[test]
    fn palette_preserves_terminal_background_and_monochrome_focus() {
        use ratatui::style::Modifier;
        for color in [true, false] {
            let mut view = View::new(color, true);
            view.update(preview());
            let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
            terminal.draw(|frame| view.draw(frame, now())).unwrap();
            let cells = terminal.backend().buffer().content();
            let find = |s: &str| cells.iter().find(|c| c.symbol() == s).unwrap();
            let selected = find("›");
            for glyph in ["⣾", "─"] {
                assert_eq!(
                    find(glyph).fg,
                    if color {
                        let (r, g, b) = crate::brand::accent();
                        Color::Rgb(r, g, b)
                    } else {
                        Color::Reset
                    }
                );
                assert_eq!(find(glyph).bg, Color::Reset);
            }
            if color {
                assert_eq!(selected.bg, Color::Rgb(154, 154, 162));
                assert_eq!(selected.fg, Color::Rgb(10, 10, 12));
            } else {
                assert!(selected.modifier.contains(Modifier::REVERSED));
            }
        }
    }

    #[test]
    fn disconnection_and_empty_never_claim_current_results() {
        let mut view = View::new(false, false);
        let waiting = render(&mut view, 80, 20, now());
        assert!(waiting.contains("Disconnected") && !waiting.contains("No registered"));
        view.update(preview());
        view.stale();
        let stale = render(&mut view, 80, 20, now());
        assert!(
            stale.contains("Disconnected") && stale.contains("Stale") && stale.contains("3h ago")
        );
        assert!(!stale.contains("Snapshot 248") && !stale.contains("2 need attention"));
        for (w, h) in [(1, 1), (12, 2), (24, 6), (40, 10)] {
            let small = render(&mut view, w, h, now());
            if w >= 12 {
                assert!(small.contains("Stale"));
            }
        }
        view.update(json!({"connected":true,"repositories":[], "sequence":"1"}));
        let empty = render(&mut view, 80, 20, now());
        assert!(empty.contains("Connected") && empty.contains("No registered repositories"));
        assert!(!empty.contains("brain"));
    }

    #[test]
    fn selection_survives_reorder_removal_and_scrolling() {
        let mut view = View::new(false, false);
        let mut data = preview();
        view.update(data.clone());
        view.key(KeyCode::Char('j'));
        data["repositories"].as_array_mut().unwrap().reverse();
        view.update(data.clone());
        assert!(render(&mut view, 80, 18, now()).contains("indexed / Destinations"));
        data["repositories"].as_array_mut().unwrap().remove(2);
        view.update(data);
        assert!(render(&mut view, 80, 18, now()).contains("brain / Destinations"));
        view.key(KeyCode::Down);
        assert!(render(&mut view, 80, 18, now()).contains("mesh / Destinations"));
        view.key(KeyCode::Char('k'));
        view.key(KeyCode::Up);
        let running = render(&mut view, 80, 18, now());
        assert!(running.contains("shards / Destinations") && running.contains("Last result"));
        assert!(
            !running
                .lines()
                .find(|line| line.contains("shards"))
                .unwrap()
                .contains("2 / 2")
        );
        let rows: Vec<_> = (0..100).map(|i|json!({"id":format!("repo-{i}"),"state":"pending","phase":"queued","destinations":[]})).collect();
        view.update(json!({"connected":true,"repositories":rows}));
        view.key(KeyCode::End);
        let last = render(&mut view, 40, 9, now());
        assert!(last.contains("repo-99") && last.contains("Pending") && last.contains("100 / 100"));
    }

    #[test]
    fn detail_pages_keep_long_ids_and_historical_qualifiers() {
        let mut data = preview();
        let repo = &mut data["repositories"][0];
        repo["id"] = json!(format!("{}-full-name", "x".repeat(54)));
        repo["stale"] = json!(true);
        repo["state"] = json!("unavailable");
        let d = &mut repo["destinations"][0];
        d["stale"] = json!(true);
        d["enabled"] = json!(false);
        d["last_result"] = json!(true);
        d["last_verified_at"] = Value::Null;
        repo["destinations"][1]["id"] = json!(format!("{}-last", "y".repeat(59)));
        repo["destinations"][1]["last_verified_at"] = json!("2026-12-25T01:00:00Z");
        let mut view = View::new(false, false);
        view.update(data);
        view.key(KeyCode::Enter);
        let mut pages = String::new();
        for _ in 0..8 {
            let page = render(&mut view, 40, 9, now());
            assert!(page.contains("Stale"), "{page}");
            pages.push_str(&page);
            view.key(KeyCode::PageDown);
        }
        for word in [
            "full-name",
            "Unavailable",
            "Disabled",
            "Last result",
            "Verification time unavailable",
            "-last",
            "01:00 UTC",
        ] {
            assert!(pages.contains(word), "{word}\n{pages}");
        }
        assert!(!pages.contains("just now"));
        view.key(KeyCode::Home);
        assert!(render(&mut view, 40, 9, now()).contains("xxxx"));
    }

    #[test]
    fn backup_shows_local_and_destination_state_with_no_color_and_resize() {
        let mut view = View::new(false, false);
        view.update(json!({"connected":true,"sequence":"1","repositories":[{"id":"notes","state":"partial","phase":"idle",
        "backup":{"label":"My Notes","version":"a".repeat(40),"saved_at":now().unix_timestamp()-120,"pending":true,"held":3,"excluded":8},
        "destinations":[
            {"id":"a","label":"Personal","role":"primary","enabled":true,"last_verified_version":"b".repeat(40),"latest_result":"blocked","reason":"sign in again"},
            {"id":"b","label":"Archive","role":"copy","enabled":true,"last_verified_version":"a".repeat(40),"latest_result":"delivered","last_verified_at":"2026-12-24T12:42:00Z"}
        ]}]}));
        let wide = render(&mut view, 104, 28, now());
        for term in [
            "My Notes",
            "Partial",
            "Saved locally 2m ago",
            "Local changes pending",
            "3 held",
            "8 excluded",
            "Remote access off",
            "Primary",
            "Personal",
            "sign in again",
            "Copy",
            "Archive",
            "Verified",
        ] {
            assert!(wide.contains(term), "{term} missing from {wide}");
        }
        assert!(wide.contains(&"a".repeat(40)));
        assert!(wide.contains(&"b".repeat(40)));
        assert!(!wide.contains("Local changes unknown"));
        view.stale();
        view.key(KeyCode::Enter);
        let narrow = render(&mut view, 40, 12, now());
        assert!(narrow.contains("Stale"));
        view.key(KeyCode::End);
        assert!(render(&mut view, 40, 12, now()).contains("Last known results"));
    }
}
