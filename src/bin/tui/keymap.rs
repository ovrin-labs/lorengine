//! Key → Command per mode, and the HELP table that feeds both the help overlay and the border hints.
use super::app::{Command, Mode, Pane};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// One row of the help table. `hint` is the short `(key, word)` shown in the border of `pane`.
pub struct HelpEntry {
    pub group: &'static str,
    pub keys: &'static str,
    pub text: &'static str,
    pub pane: Option<Pane>,
    pub hint: Option<(&'static str, &'static str)>,
}

const fn entry(
    group: &'static str,
    keys: &'static str,
    text: &'static str,
    pane: Option<Pane>,
    hint: Option<(&'static str, &'static str)>,
) -> HelpEntry {
    HelpEntry {
        group,
        keys,
        text,
        pane,
        hint,
    }
}

/// Group order is the order of the help overlay.
pub const GROUPS: [&str; 8] = [
    "navigate",
    "query",
    "refine",
    "admission",
    "lifecycle",
    "jobs",
    "state",
    "view",
];

pub static HELP: &[HelpEntry] = &[
    entry(
        "state",
        "C/P/E/D",
        "census/policy/estimate/decide",
        None,
        None,
    ),
    entry(
        "navigate",
        "⇥ / ⇧⇥",
        "next, previous pane",
        Some(Pane::Source),
        Some(("⇥", "pane")),
    ),
    entry("navigate", "1-5", "focus pane", None, None),
    entry(
        "navigate",
        "j k ↓ ↑",
        "move",
        Some(Pane::Source),
        Some(("j/k", "scroll")),
    ),
    entry(
        "navigate",
        "g G ⇱ ⇲",
        "ends",
        Some(Pane::Source),
        Some(("g/G", "ends")),
    ),
    entry("navigate", "⇞ ⇟", "page", None, None),
    entry(
        "query",
        "/",
        "search",
        Some(Pane::Results),
        Some(("/", "search")),
    ),
    entry(
        "query",
        "c",
        "scope all→code→docs",
        Some(Pane::Results),
        Some(("c", "scope")),
    ),
    entry(
        "query",
        "↵ or d",
        "open hit in source",
        Some(Pane::Results),
        Some(("↵", "open")),
    ),
    entry(
        "refine",
        "b",
        "boost path",
        Some(Pane::Results),
        Some(("b", "boost")),
    ),
    entry(
        "refine",
        "x",
        "exclude chunk",
        Some(Pane::Results),
        Some(("x", "-chunk")),
    ),
    entry(
        "refine",
        "e",
        "exclude path",
        Some(Pane::Results),
        Some(("e", "-path")),
    ),
    entry(
        "refine",
        "z",
        "reset refinements",
        Some(Pane::Results),
        Some(("z", "reset")),
    ),
    entry(
        "admission",
        "a",
        "preview path",
        Some(Pane::Plan),
        Some(("a", "preview")),
    ),
    entry(
        "admission",
        "y",
        "apply preview (YES)",
        Some(Pane::Plan),
        Some(("y", "apply")),
    ),
    entry("lifecycle", "s", "start (YES)", None, Some(("s", "start"))),
    entry("lifecycle", "t", "stop (YES)", None, Some(("t", "stop"))),
    entry(
        "lifecycle",
        "l",
        "lock off (YES)",
        None,
        Some(("l", "lock")),
    ),
    entry(
        "lifecycle",
        "u",
        "unlock (YES)",
        None,
        Some(("u", "unlock")),
    ),
    entry(
        "jobs",
        "o",
        "observe active job",
        Some(Pane::Job),
        Some(("o", "observe")),
    ),
    entry(
        "jobs",
        "v",
        "job status",
        Some(Pane::Job),
        Some(("v", "status")),
    ),
    entry(
        "jobs",
        "n",
        "cancel job (YES)",
        Some(Pane::Job),
        Some(("n", "cancel")),
    ),
    entry("state", "p", "governed index / policy / caller", None, None),
    entry(
        "state",
        "r",
        "inspect disk",
        Some(Pane::State),
        Some(("r", "inspect")),
    ),
    entry(
        "state",
        "h",
        "health + status",
        Some(Pane::State),
        Some(("h", "health")),
    ),
    entry("view", "m", "memory", None, Some(("m", "memory"))),
    entry("view", "?", "help", None, Some(("?", "help"))),
    entry("view", "esc", "close", None, None),
    entry("view", "^L", "redraw", None, None),
    entry("view", "q", "quit", None, Some(("q", "quit"))),
];

/// Border hints for one pane, in table order. The lifecycle and view hints belong to the bottom bar.
pub fn pane_hints(pane: Pane) -> Vec<(&'static str, &'static str)> {
    let mut hints: Vec<_> = HELP
        .iter()
        .filter(|e| e.pane == Some(pane))
        .filter_map(|e| e.hint)
        .collect();
    // The open and pane-cycling hints close the row.
    hints.sort_by_key(|(key, _)| matches!(*key, "⇥" | "↵"));
    hints
}

/// Hints for the bottom bar: lifecycle keys, then help and quit.
pub fn global_hints() -> Vec<(&'static str, &'static str)> {
    HELP.iter()
        .filter(|e| e.pane.is_none() && matches!(e.group, "lifecycle" | "view"))
        .filter_map(|e| e.hint)
        .collect()
}

/// Entries of one help group, in table order.
pub fn group(name: &str) -> Vec<&'static HelpEntry> {
    HELP.iter().filter(|e| e.group == name).collect()
}

/// Resolve a key press for the current mode.
pub fn resolve(mode: &Mode, key: KeyEvent) -> Command {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match mode {
        Mode::Normal => normal(key.code, ctrl, alt),
        Mode::Search(_) | Mode::Path(_) | Mode::Confirm(_) => input(key.code, ctrl, alt),
        Mode::Help => match key.code {
            KeyCode::Char('c') if ctrl => Command::QuitNow,
            KeyCode::Char('l') if ctrl => Command::Redraw,
            KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Esc if !ctrl => Command::Escape,
            _ => Command::Noop,
        },
    }
}

fn normal(code: KeyCode, ctrl: bool, alt: bool) -> Command {
    if ctrl {
        return match code {
            KeyCode::Char('c') => Command::QuitNow,
            KeyCode::Char('d') => Command::PageDown,
            KeyCode::Char('u') => Command::PageUp,
            KeyCode::Char('l') => Command::Redraw,
            _ => Command::Noop,
        };
    }
    if alt {
        return Command::Noop;
    }
    match code {
        KeyCode::Tab => Command::FocusNext,
        KeyCode::BackTab => Command::FocusPrev,
        KeyCode::Down => Command::Down,
        KeyCode::Up => Command::Up,
        KeyCode::PageDown => Command::PageDown,
        KeyCode::PageUp => Command::PageUp,
        KeyCode::Home => Command::Top,
        KeyCode::End => Command::Bottom,
        KeyCode::Enter => Command::Open,
        KeyCode::Esc => Command::Escape,
        KeyCode::Char(c) => match c {
            '?' => Command::Help,
            'q' => Command::Quit,
            'm' => Command::ToggleMemory,
            '1' => Command::FocusPane(Pane::State),
            '2' => Command::FocusPane(Pane::Job),
            '3' => Command::FocusPane(Pane::Plan),
            '4' => Command::FocusPane(Pane::Results),
            '5' => Command::FocusPane(Pane::Source),
            'j' => Command::Down,
            'k' => Command::Up,
            'g' => Command::Top,
            'G' => Command::Bottom,
            'd' => Command::ToggleDetail,
            '/' => Command::Search,
            'c' => Command::Scope,
            'b' => Command::Boost,
            'x' => Command::ExcludeChunk,
            'e' => Command::ExcludePath,
            'z' => Command::Reset,
            'r' => Command::Inspect,
            'h' => Command::Health,
            'a' => Command::Preview,
            'y' => Command::Apply,
            'o' => Command::Observe,
            'v' => Command::JobStatus,
            'n' => Command::Cancel,
            's' => Command::Start,
            't' => Command::Stop,
            'l' => Command::LockOff,
            'u' => Command::Unlock,
            _ => Command::Noop,
        },
        _ => Command::Noop,
    }
}

fn input(code: KeyCode, ctrl: bool, alt: bool) -> Command {
    if ctrl {
        return match code {
            KeyCode::Char('c') => Command::InputCancel,
            KeyCode::Char('u') => Command::InputClear,
            KeyCode::Char('l') => Command::Redraw,
            _ => Command::Noop,
        };
    }
    if alt {
        return Command::Noop;
    }
    match code {
        KeyCode::Esc => Command::InputCancel,
        KeyCode::Enter => Command::InputSubmit,
        KeyCode::Backspace => Command::InputBackspace,
        KeyCode::Delete => Command::InputDelete,
        KeyCode::Left => Command::InputLeft,
        KeyCode::Right => Command::InputRight,
        KeyCode::Home => Command::InputHome,
        KeyCode::End => Command::InputEnd,
        KeyCode::Char(c) => Command::InputChar(c),
        _ => Command::Noop,
    }
}

#[cfg(test)]
mod tests {
    use super::super::app::Input;
    use super::*;
    use crossterm::event::KeyEventKind;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        let mut event = KeyEvent::new(code, modifiers);
        event.kind = KeyEventKind::Press;
        event
    }
    fn plain(c: char) -> KeyEvent {
        key(KeyCode::Char(c), KeyModifiers::NONE)
    }

    #[test]
    fn every_documented_normal_key_resolves() {
        let n = Mode::Normal;
        let cases: Vec<(KeyEvent, Command)> = vec![
            (plain('?'), Command::Help),
            (plain('q'), Command::Quit),
            (
                key(KeyCode::Char('c'), KeyModifiers::CONTROL),
                Command::QuitNow,
            ),
            (key(KeyCode::Tab, KeyModifiers::NONE), Command::FocusNext),
            (
                key(KeyCode::BackTab, KeyModifiers::SHIFT),
                Command::FocusPrev,
            ),
            (plain('1'), Command::FocusPane(Pane::State)),
            (plain('2'), Command::FocusPane(Pane::Job)),
            (plain('3'), Command::FocusPane(Pane::Plan)),
            (plain('4'), Command::FocusPane(Pane::Results)),
            (plain('5'), Command::FocusPane(Pane::Source)),
            (plain('j'), Command::Down),
            (key(KeyCode::Down, KeyModifiers::NONE), Command::Down),
            (plain('k'), Command::Up),
            (key(KeyCode::Up, KeyModifiers::NONE), Command::Up),
            (plain('g'), Command::Top),
            (key(KeyCode::Home, KeyModifiers::NONE), Command::Top),
            (
                key(KeyCode::Char('G'), KeyModifiers::SHIFT),
                Command::Bottom,
            ),
            (key(KeyCode::End, KeyModifiers::NONE), Command::Bottom),
            (
                key(KeyCode::PageDown, KeyModifiers::NONE),
                Command::PageDown,
            ),
            (
                key(KeyCode::Char('d'), KeyModifiers::CONTROL),
                Command::PageDown,
            ),
            (key(KeyCode::PageUp, KeyModifiers::NONE), Command::PageUp),
            (
                key(KeyCode::Char('u'), KeyModifiers::CONTROL),
                Command::PageUp,
            ),
            (key(KeyCode::Enter, KeyModifiers::NONE), Command::Open),
            (plain('d'), Command::ToggleDetail),
            (plain('/'), Command::Search),
            (plain('c'), Command::Scope),
            (plain('b'), Command::Boost),
            (plain('x'), Command::ExcludeChunk),
            (plain('e'), Command::ExcludePath),
            (plain('z'), Command::Reset),
            (plain('r'), Command::Inspect),
            (plain('h'), Command::Health),
            (plain('a'), Command::Preview),
            (plain('y'), Command::Apply),
            (plain('o'), Command::Observe),
            (plain('v'), Command::JobStatus),
            (plain('n'), Command::Cancel),
            (plain('s'), Command::Start),
            (plain('t'), Command::Stop),
            (plain('l'), Command::LockOff),
            (plain('u'), Command::Unlock),
            (key(KeyCode::Esc, KeyModifiers::NONE), Command::Escape),
            (
                key(KeyCode::Char('l'), KeyModifiers::CONTROL),
                Command::Redraw,
            ),
        ];
        for (event, expected) in cases {
            assert_eq!(resolve(&n, event), expected, "{event:?}");
        }
    }

    #[test]
    fn escape_never_quits_in_any_mode() {
        let esc = key(KeyCode::Esc, KeyModifiers::NONE);
        let modes = [
            Mode::Normal,
            Mode::Help,
            Mode::Search(Input::default()),
            Mode::Path(Input::default()),
        ];
        for mode in &modes {
            let cmd = resolve(mode, esc);
            assert!(!matches!(cmd, Command::Quit | Command::QuitNow), "{cmd:?}");
        }
    }

    #[test]
    fn prompts_edit_text_and_arrows_never_cancel() {
        let m = Mode::Search(Input::default());
        assert_eq!(resolve(&m, plain('q')), Command::InputChar('q'));
        assert_eq!(resolve(&m, plain('é')), Command::InputChar('é'));
        assert_eq!(
            resolve(&m, key(KeyCode::Left, KeyModifiers::NONE)),
            Command::InputLeft
        );
        assert_eq!(
            resolve(&m, key(KeyCode::Up, KeyModifiers::NONE)),
            Command::Noop
        );
        assert_eq!(
            resolve(&m, key(KeyCode::Enter, KeyModifiers::NONE)),
            Command::InputSubmit
        );
        assert_eq!(
            resolve(&m, key(KeyCode::Char('u'), KeyModifiers::CONTROL)),
            Command::InputClear
        );
        assert_eq!(
            resolve(&m, key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Command::InputCancel
        );
    }

    #[test]
    fn help_closes_on_question_mark_escape_and_q() {
        for c in [
            plain('?'),
            plain('q'),
            key(KeyCode::Esc, KeyModifiers::NONE),
        ] {
            assert_eq!(resolve(&Mode::Help, c), Command::Escape);
        }
    }

    #[test]
    fn help_table_feeds_border_hints() {
        assert_eq!(
            pane_hints(Pane::State),
            vec![("r", "inspect"), ("h", "health")]
        );
        assert_eq!(
            pane_hints(Pane::Job),
            vec![("o", "observe"), ("v", "status"), ("n", "cancel")]
        );
        assert_eq!(
            pane_hints(Pane::Plan),
            vec![("a", "preview"), ("y", "apply")]
        );
        assert_eq!(pane_hints(Pane::Results).len(), 7);
        assert_eq!(
            pane_hints(Pane::Source),
            vec![("j/k", "scroll"), ("g/G", "ends"), ("⇥", "pane")]
        );
        assert_eq!(
            global_hints(),
            vec![
                ("s", "start"),
                ("t", "stop"),
                ("l", "lock"),
                ("u", "unlock"),
                ("m", "memory"),
                ("?", "help"),
                ("q", "quit")
            ]
        );
        for g in GROUPS {
            assert!(!group(g).is_empty(), "{g}");
        }
    }
}
