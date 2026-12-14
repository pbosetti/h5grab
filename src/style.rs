//! Glyphs and colours shared by the TUI and the command-line output.

use ratatui::style::Color;

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Default)]
pub enum IconSet {
    /// Unicode symbols that render in any modern monospace font
    #[default]
    Unicode,
    /// Nerd Font icons (needs a patched font, see nerdfonts.com)
    Nerd,
    /// Plain ASCII, for limited terminals
    Ascii,
}

impl IconSet {
    /// `--icons`, else `HDF5BROWSR_ICONS`, else Unicode.
    pub fn resolve(cli: Option<IconSet>) -> IconSet {
        if let Some(s) = cli {
            return s;
        }
        match std::env::var("HDF5BROWSR_ICONS").unwrap_or_default().to_ascii_lowercase().as_str() {
            "nerd" => IconSet::Nerd,
            "ascii" => IconSet::Ascii,
            _ => IconSet::Unicode,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Glyphs {
    pub app: &'static str,
    pub root: &'static str,
    pub group: &'static str,
    pub group_open: &'static str,
    pub colgroup: &'static str,
    pub table: &'static str,
    pub matrix: &'static str,
    pub vector: &'static str,
    pub cube: &'static str,
    pub scalar: &'static str,
    pub empty: &'static str,
    pub link: &'static str,
    pub ext_link: &'static str,
    pub broken: &'static str,
    pub datatype: &'static str,
    pub expanded: &'static str,
    pub collapsed: &'static str,
    pub leaf: &'static str,
    pub branch: &'static str,
    pub last: &'static str,
    pub pipe: &'static str,
    pub blank: &'static str,
    pub export: &'static str,
    pub ok: &'static str,
    pub err: &'static str,
    pub warn: &'static str,
    pub info: &'static str,
    pub attr: &'static str,
    pub dot: &'static str,
    pub arrow: &'static str,
    pub radio_on: &'static str,
    pub radio_off: &'static str,
    pub check_on: &'static str,
    pub check_off: &'static str,
}

impl Glyphs {
    pub fn new(set: IconSet) -> Self {
        match set {
            IconSet::Unicode => Glyphs {
                app: "◈",
                root: "◈",
                group: "◆",
                group_open: "◇",
                colgroup: "▥",
                table: "▦",
                matrix: "▤",
                vector: "≡",
                cube: "▩",
                scalar: "•",
                empty: "∅",
                link: "↪",
                ext_link: "⇗",
                broken: "✗",
                datatype: "τ",
                expanded: "▾",
                collapsed: "▸",
                leaf: "─",
                branch: "├─",
                last: "└─",
                pipe: "│ ",
                blank: "  ",
                export: "⇩",
                ok: "✓",
                err: "✗",
                warn: "!",
                info: "●",
                attr: "@",
                dot: "·",
                arrow: "→",
                radio_on: "◉",
                radio_off: "○",
                check_on: "☑",
                check_off: "☐",
            },
            IconSet::Nerd => Glyphs {
                app: "\u{f1c0}",
                root: "\u{f1c0}",
                group: "\u{f07b}",
                group_open: "\u{f07c}",
                colgroup: "\u{f00b}",
                table: "\u{f0ce}",
                matrix: "\u{f00a}",
                vector: "\u{f03a}",
                cube: "\u{f1b3}",
                scalar: "\u{f292}",
                empty: "\u{f10c}",
                link: "\u{f0c1}",
                ext_link: "\u{f08e}",
                broken: "\u{f127}",
                datatype: "\u{f02b}",
                expanded: "▾",
                collapsed: "▸",
                leaf: "─",
                branch: "├─",
                last: "└─",
                pipe: "│ ",
                blank: "  ",
                export: "\u{f019}",
                ok: "\u{f00c}",
                err: "\u{f00d}",
                warn: "\u{f071}",
                info: "\u{f05a}",
                attr: "\u{f02c}",
                dot: "·",
                arrow: "→",
                radio_on: "◉",
                radio_off: "○",
                check_on: "\u{f046}",
                check_off: "\u{f096}",
            },
            IconSet::Ascii => Glyphs {
                app: "#",
                root: "#",
                group: "+",
                group_open: "-",
                colgroup: "C",
                table: "T",
                matrix: "M",
                vector: "V",
                cube: "N",
                scalar: "s",
                empty: "0",
                link: ">",
                ext_link: "^",
                broken: "x",
                datatype: "t",
                expanded: "v",
                collapsed: ">",
                leaf: "-",
                branch: "|-",
                last: "`-",
                pipe: "| ",
                blank: "  ",
                export: "v",
                ok: "ok",
                err: "x",
                warn: "!",
                info: "i",
                attr: "@",
                dot: "-",
                arrow: "->",
                radio_on: "(*)",
                radio_off: "( )",
                check_on: "[x]",
                check_off: "[ ]",
            },
        }
    }
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub fg: Color,
    pub dim: Color,
    pub faint: Color,
    pub accent: Color,
    pub accent2: Color,
    pub sel_bg: Color,
    pub bar_bg: Color,
    pub ok: Color,
    pub warn: Color,
    pub err: Color,
    pub num: Color,
    pub string: Color,
    pub boolean: Color,
    pub enumc: Color,
    pub group: Color,
    pub table: Color,
    pub matrix: Color,
    pub vector: Color,
    pub link: Color,
    /// Whether the selection is shown with a background colour (truecolor)
    /// or with reverse video (16-colour terminals).
    pub rich: bool,
}

impl Theme {
    pub fn detect() -> Theme {
        let colorterm = std::env::var("COLORTERM").unwrap_or_default().to_ascii_lowercase();
        let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
        let truecolor = colorterm.contains("truecolor")
            || colorterm.contains("24bit")
            || matches!(program.as_str(), "iTerm.app" | "WezTerm" | "ghostty" | "vscode" | "Hyper" | "Tabby");
        if truecolor { Theme::truecolor() } else { Theme::ansi() }
    }

    /// A Tokyo-Night inspired palette.
    pub fn truecolor() -> Theme {
        let rgb = |h: u32| Color::Rgb((h >> 16) as u8, (h >> 8) as u8, h as u8);
        Theme {
            fg: rgb(0xc0caf5),
            dim: rgb(0x737aa2),
            faint: rgb(0x3b4261),
            accent: rgb(0x7aa2f7),
            accent2: rgb(0xbb9af7),
            sel_bg: rgb(0x2e3c64),
            bar_bg: rgb(0x1f2335),
            ok: rgb(0x9ece6a),
            warn: rgb(0xe0af68),
            err: rgb(0xf7768e),
            num: rgb(0x7dcfff),
            string: rgb(0x9ece6a),
            boolean: rgb(0xff9e64),
            enumc: rgb(0xe0af68),
            group: rgb(0x7aa2f7),
            table: rgb(0xe0af68),
            matrix: rgb(0xbb9af7),
            vector: rgb(0x7dcfff),
            link: rgb(0x73daca),
            rich: true,
        }
    }

    pub fn ansi() -> Theme {
        Theme {
            fg: Color::Reset,
            dim: Color::DarkGray,
            faint: Color::DarkGray,
            accent: Color::Blue,
            accent2: Color::Magenta,
            sel_bg: Color::Blue,
            bar_bg: Color::Reset,
            ok: Color::Green,
            warn: Color::Yellow,
            err: Color::Red,
            num: Color::Cyan,
            string: Color::Green,
            boolean: Color::Magenta,
            enumc: Color::Yellow,
            group: Color::Blue,
            table: Color::Yellow,
            matrix: Color::Magenta,
            vector: Color::Cyan,
            link: Color::Cyan,
            rich: false,
        }
    }
}
