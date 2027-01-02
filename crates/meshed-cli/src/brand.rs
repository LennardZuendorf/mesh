use std::{env, io::IsTerminal};

pub(crate) const MARK: [&str; 3] = ["⣾⣿⣦⣤⣴⣿⣷", "⠈⠙⢷⣀⡾⠋⠁", "⠀⠀⢿⣿⡿⠀⠀"];
pub(crate) const LARGE_MARK: [&str; 5] = [
    "⣴⣿⣿⣶⣀⣀⣀⣶⣿⣿⣦",
    "⢿⣿⣿⣿⠛⠛⠛⣿⣿⣿⡿",
    "⠀⠈⠙⢿⣧⣀⣼⡿⠋⠁⠀",
    "⠀⠀⠀⢸⣿⣿⣿⡇⠀⠀⠀",
    "⠀⠀⠀⠘⢿⣿⡿⠃⠀⠀⠀",
];

pub(crate) fn unicode() -> bool {
    env::var("TERM").as_deref() != Ok("dumb")
        && ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .find_map(|key| env::var(key).ok().filter(|s| !s.is_empty()))
            .is_none_or(|locale| {
                locale
                    .to_ascii_lowercase()
                    .replace('-', "")
                    .contains("utf8")
            })
}

pub(crate) fn color() -> bool {
    env::var("TERM").is_ok_and(|term| !term.is_empty() && term != "dumb")
        && env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

pub(crate) fn accent() -> (u8, u8, u8) {
    // Use the light theme only when the terminal advertises a white background.
    if env::var("COLORFGBG").is_ok_and(|s| matches!(s.rsplit(';').next(), Some("7" | "15"))) {
        (86, 86, 96)
    } else {
        (154, 154, 162)
    }
}

pub(crate) fn help(root: &clap::Command) -> String {
    let tty = std::io::stdout().is_terminal();
    let width = if tty {
        crossterm::terminal::size().map_or(80, |(w, _)| usize::from(w))
    } else {
        80
    };
    render(root, width, tty && unicode(), (tty && color()).then(accent))
}

fn render(
    root: &clap::Command,
    width: usize,
    unicode: bool,
    accent: Option<(u8, u8, u8)>,
) -> String {
    use std::fmt::Write;
    let (bold, grey, reset) = if let Some((r, g, b)) = accent {
        ("\x1b[1m", format!("\x1b[38;2;{r};{g};{b}m"), "\x1b[0m")
    } else {
        ("", String::new(), "")
    };
    let mut out = String::new();
    let compact = width < 60;
    let title = format!("{bold}Mesh{reset}");
    let description = if width >= 68 {
        "Manage your Data Mesh. Keep your repositories in sync."
    } else {
        "Manage your Data Mesh and sync repositories."
    };
    if unicode && !compact {
        for (i, glyph) in LARGE_MARK.iter().enumerate() {
            write!(out, "{grey}{glyph}{reset}").unwrap();
            match i {
                1 => write!(out, "   {title}").unwrap(),
                2 => write!(out, "   {grey}{description}{reset}").unwrap(),
                _ => {}
            }
            out.push('\n');
        }
    } else if compact {
        let mark = if unicode { "∵ " } else { "" };
        writeln!(out, "{grey}{mark}{reset}{title}").unwrap();
    } else {
        writeln!(out, "{title}  {description}").unwrap();
    }
    let heading = |label: &str| format!("\n{bold}{label}{reset}\n");
    let indent = if compact { "" } else { "  " };
    out.push_str(&heading("Usage"));
    writeln!(
        out,
        "{indent}{bold}mesh{reset} {grey}<command> [options]{reset}"
    )
    .unwrap();
    out.push_str(&heading("Commands"));
    for (name, summary) in root
        .get_subcommands()
        .map(|cmd| (cmd.get_name(), cmd.get_about().unwrap().to_string()))
        .chain([("help", "Show help for a command".to_owned())])
    {
        let column: usize = if compact { 12 } else { 16 };
        let padding = " ".repeat(column.saturating_sub(name.len()));
        write!(out, "{indent}{bold}{name}{reset}{padding}").unwrap();
        let start = indent.len() + column;
        let mut cursor = start;
        for word in summary.split_whitespace() {
            if cursor > start && cursor + 1 + word.len() > width {
                write!(out, "\n{}", " ".repeat(start)).unwrap();
                cursor = start;
            }
            if cursor > start {
                out.push(' ');
                cursor += 1;
            }
            out.push_str(word);
            cursor += word.len();
        }
        out.push('\n');
    }
    out.push_str(&heading("Examples"));
    writeln!(out, "{indent}mesh doctor --json").unwrap();
    writeln!(out, "{indent}mesh help backup").unwrap();
    writeln!(out, "{indent}mesh help repo").unwrap();
    let continuation = " \\\n  ";
    let status_gap = if width < 44 { continuation } else { " " };
    let tui_gap = if width < 29 { continuation } else { " " };
    let json_gap = if width < 29 { continuation } else { " " };
    writeln!(
        out,
        r#"{indent}mesh status show{status_gap}{grey}--runtime "$RUNTIME"{json_gap}--json{reset}"#
    )
    .unwrap();
    writeln!(
        out,
        r#"{indent}mesh tui{tui_gap}{grey}--runtime "$RUNTIME"{reset}"#
    )
    .unwrap();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn help_respects_width_monochrome_and_unicode() {
        let root = clap::Command::new("mesh").subcommand(
            clap::Command::new("operation").about("Inspect a receipt or wait for completion"),
        );
        let wide = render(&root, 80, true, Some((154, 154, 162)));
        assert!(wide.contains("\x1b[38;2;154;154;162m"));
        assert!(wide.contains("\x1b[1mMesh"));
        assert!(!wide.contains('─'));
        for line in LARGE_MARK {
            assert!(wide.contains(line));
        }
        for width in [24, 32, 40, 44, 48, 80] {
            for unicode in [true, false] {
                let plain = render(&root, width, unicode, None);
                assert!(!plain.contains('\x1b'));
                assert_eq!(plain.is_ascii(), !unicode);
                assert_eq!(plain.contains("∵ Mesh"), unicode && width < 60);
                assert!(
                    plain.lines().all(|l| l.chars().count() <= width),
                    "{width}: {plain}"
                );
            }
        }
    }
}
