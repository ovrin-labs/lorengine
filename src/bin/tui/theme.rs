//! Theme loading: Omarchy `colors.toml` semantic roles with an ANSI-16 fallback.
use ratatui::style::Color;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub name: String,
    pub accent: Color,
    pub selection: Color,
    pub muted: Color,
    pub fg: Color,
    pub fg_dim: Color,
    pub fg_bright: Color,
    pub bar_bg: Color,
    pub badge_bg: Color,
    pub red: Color,
    pub orange: Color,
    pub green: Color,
    pub cyan: Color,
    pub blue: Color,
    pub magenta: Color,
}

/// ANSI-16 palette used when no theme file is readable or `--theme ansi` is given.
pub fn fallback() -> Theme {
    Theme {
        name: "ansi".into(),
        accent: Color::Indexed(3),
        selection: Color::Indexed(0),
        muted: Color::Indexed(8),
        fg: Color::Reset,
        fg_dim: Color::Indexed(7),
        fg_bright: Color::Indexed(15),
        bar_bg: Color::Indexed(0),
        badge_bg: Color::Indexed(8),
        red: Color::Indexed(1),
        orange: Color::Indexed(11),
        green: Color::Indexed(2),
        cyan: Color::Indexed(6),
        blue: Color::Indexed(4),
        magenta: Color::Indexed(5),
    }
}

fn hex(value: &str) -> Option<Color> {
    let v = value.trim().strip_prefix('#')?;
    if v.len() != 6 || !v.is_ascii() {
        return None;
    }
    let channel = |i: usize| u8::from_str_radix(&v[i..i + 2], 16).ok();
    Some(Color::Rgb(channel(0)?, channel(2)?, channel(4)?))
}

/// Parse a flat Omarchy `colors.toml`; each missing or malformed key keeps its fallback value.
pub fn parse(path: &Path) -> Option<Theme> {
    let text = std::fs::read_to_string(path).ok()?;
    let table: toml::Table = text.parse().ok()?;
    let get = |key: &str, default: Color| {
        table
            .get(key)
            .and_then(|v| v.as_str())
            .and_then(hex)
            .unwrap_or(default)
    };
    let base = fallback();
    Some(Theme {
        name: format!("omarchy:{}", path.display()),
        accent: get("accent", base.accent),
        selection: get("selection", base.selection),
        muted: get("muted", base.muted),
        fg: get("foreground", base.fg),
        fg_dim: get("light_foreground", base.fg_dim),
        fg_bright: get("bright_foreground", base.fg_bright),
        bar_bg: get("dark_background", base.bar_bg),
        badge_bg: get("lighter_background", base.badge_bg),
        red: get("red", base.red),
        orange: get("orange", base.orange),
        green: get("green", base.green),
        cyan: get("cyan", base.cyan),
        blue: get("blue", base.blue),
        magenta: get("magenta", base.magenta),
    })
}

fn omarchy_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".local/state/omarchy/current/theme/colors.toml"))
}

/// `ansi` → fallback; a path → that file; `None` → `$LORENGINE_THEME`, then the Omarchy file.
/// Any failure yields the fallback.
pub fn load(explicit: Option<&str>) -> Theme {
    match explicit {
        Some("ansi") => fallback(),
        Some(path) => parse(Path::new(path)).unwrap_or_else(fallback),
        None => std::env::var_os("LORENGINE_THEME")
            .map(PathBuf::from)
            .or_else(omarchy_path)
            .and_then(|path| parse(&path))
            .unwrap_or_else(fallback),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tui/colors.toml")
    }

    #[test]
    fn parses_the_omarchy_fixture() {
        let theme = parse(&fixture()).expect("fixture parses");
        assert_eq!(theme.accent, Color::Rgb(0xd9, 0xa9, 0x3c));
        assert_eq!(theme.selection, Color::Rgb(0x33, 0x30, 0x1f));
        assert_eq!(theme.bar_bg, Color::Rgb(0x0b, 0x0b, 0x0d));
        assert_eq!(theme.badge_bg, Color::Rgb(0x1f, 0x1f, 0x24));
        assert_eq!(theme.fg_bright, Color::Rgb(0xf4, 0xf1, 0xea));
        assert_eq!(theme.red, Color::Rgb(0xd1, 0x5f, 0x4e));
        assert!(theme.name.starts_with("omarchy:"));
    }

    #[test]
    fn falls_back_on_garbage_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.toml");
        std::fs::write(&bad, "this is = = not toml [[[").unwrap();
        assert!(parse(&bad).is_none());
        assert_eq!(load(Some(bad.to_str().unwrap())), fallback());
        assert_eq!(load(Some("/nonexistent/colors.toml")), fallback());
        assert_eq!(load(Some("ansi")).name, "ansi");
    }

    #[test]
    fn missing_or_malformed_keys_take_their_own_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let partial = dir.path().join("partial.toml");
        std::fs::write(&partial, "accent = \"#102030\"\nred = \"nonsense\"\n").unwrap();
        let theme = parse(&partial).unwrap();
        assert_eq!(theme.accent, Color::Rgb(0x10, 0x20, 0x30));
        assert_eq!(theme.red, fallback().red);
        assert_eq!(theme.green, fallback().green);
    }
}
