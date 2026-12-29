//! What the Settings window shows: one row per option. Pure data, no GPUI.
//!
//! A new option in `config/schema.rs` needs a row here; the coverage test
//! below compares this table with the generated config file.

use std::time::Duration;

use serde::Serialize;

use super::write::{SettingValue, round};
use crate::config::schema::{ColorsConfig, DurationText};
use crate::config::theme::PRESET_NAMES;
use crate::config::{Config, Theme};
use crate::palette::fuzzy_match;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Appearance,
    Terminal,
    Tabs,
    StatusBar,
    FileTree,
    Workspaces,
    Commands,
    Editor,
    Prompt,
    Keys,
    Privacy,
}

impl Section {
    pub const ALL: &[Section] = &[
        Section::Appearance,
        Section::Terminal,
        Section::Tabs,
        Section::StatusBar,
        Section::FileTree,
        Section::Workspaces,
        Section::Commands,
        Section::Editor,
        Section::Prompt,
        Section::Keys,
        Section::Privacy,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Terminal => "Terminal",
            Section::Tabs => "Tabs & panes",
            Section::StatusBar => "Status bar",
            Section::FileTree => "File tree",
            Section::Workspaces => "Workspaces",
            Section::Commands => "Commands",
            Section::Editor => "Editor & preview",
            Section::Prompt => "Prompt",
            Section::Keys => "Keys",
            Section::Privacy => "Privacy",
        }
    }
}

/// When a change takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applies {
    Live,
    NewSessions,
    NewWindows,
    NextLaunch,
}

impl Applies {
    pub fn note(self) -> Option<&'static str> {
        match self {
            Applies::Live => None,
            Applies::NewSessions => Some("applies to new sessions"),
            Applies::NewWindows => Some("applies to new windows"),
            Applies::NextLaunch => Some("turning it on waits for the next launch"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Control {
    Toggle,
    /// TOML spelling, then label.
    Choice(&'static [(&'static str, &'static str)]),
    /// The theme list, with swatches.
    Theme,
    /// A theme from a menu, or none.
    ThemeMenu,
    Number {
        min: f64,
        max: f64,
        step: f64,
        decimals: u8,
    },
    Slider {
        min: f64,
        max: f64,
    },
    /// Emptied, an optional one takes its key out of the file.
    Text {
        placeholder: &'static str,
        optional: bool,
    },
    Duration,
    /// The first family from a menu, the fallbacks as a list.
    Font,
    StringList,
}

pub struct Setting {
    pub section: Section,
    pub path: &'static [&'static str],
    pub label: &'static str,
    pub help: &'static str,
    pub control: Control,
    pub applies: Applies,
    /// Whether the option does anything on this platform.
    pub shown: bool,
    /// The value in use, defaults included.
    pub get: fn(&Config) -> SettingValue,
}

impl Setting {
    pub fn default(&self) -> SettingValue {
        (self.get)(&Config::default())
    }

    /// Whether writing `value` would do anything. Picking the theme already in
    /// use does when there are colors set over it: that takes them out.
    pub fn changes(&self, config: &Config, value: &SettingValue) -> bool {
        (self.get)(config) != *value
            || (self.control == Control::Theme && has_overrides(&config.colors))
    }

    /// The heading the row goes under.
    pub fn group(&self) -> &'static str {
        match self.path[0] {
            "bell" | "copy_on_select" => "Bell and selection",
            "colors" => "Theme",
            "commands" => "Command log",
            "crash_reports" => "Privacy",
            "cursor" => "Cursor",
            "editor" => "Editor",
            "font" => "Font",
            "images" => "Images",
            "markdown" => "Markdown",
            "minimalist" => "Window",
            "notifications" => "Notifications",
            "prompt" => "Prompt",
            "shell" => "Shell",
            "status_bar" => "Status bar",
            "tabs" => "Tabs",
            "tree" => "File tree",
            "window" => "Window",
            "workspaces" => "Workspaces",
            other => other,
        }
    }

    /// Whether the value is typed rather than picked.
    pub fn is_typed(&self) -> bool {
        matches!(
            self.control,
            Control::Number { .. } | Control::Text { .. } | Control::Duration | StringList
        )
    }

    /// A value the way its control shows it.
    pub fn show(&self, value: &SettingValue) -> String {
        match value {
            SettingValue::Unset => String::new(),
            Bool(b) => b.to_string(),
            SettingValue::Int(i) => i.to_string(),
            SettingValue::Float(f) => {
                let decimals = match self.control {
                    Control::Number { decimals, .. } => decimals,
                    _ => 2,
                };
                // More places than the control steps in are the user's own.
                if round(*f, decimals) == *f {
                    format!("{f:.*}", usize::from(decimals))
                } else {
                    f.to_string()
                }
            }
            Text(s) => s.clone(),
            List(items) => items.join(", "),
        }
    }

    /// Whether half a value does harm, so that a pause in typing isn't enough
    /// to save it: "5" on the way to "50000" lines of scrollback would throw
    /// away the output already there, and half a path is no shell.
    fn waits_until_done(&self) -> bool {
        matches!(self.control, Control::Text { .. })
            || matches!(
                self.path,
                ["shell", "scrollback"] | ["images", "memory_limit"]
            )
    }

    /// What typed `text` means, in place of `current`. `Ok(None)` isn't to be
    /// saved yet: a number that may be on its way to a valid one ("1" before
    /// "14"), or a row that waits. Once `done` a number is brought in range.
    pub fn parse(
        &self,
        text: &str,
        current: &SettingValue,
        done: bool,
    ) -> Result<Option<SettingValue>, String> {
        let trimmed = text.trim();
        match self.control {
            Control::Number { min, max, .. } => {
                let n = trimmed
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .ok_or("not a number")?;
                let (min, max) = reach(min, max, current);
                if !done && (self.waits_until_done() || !(min..=max).contains(&n)) {
                    return Ok(None);
                }
                Ok(Some(self.number(n.clamp(min, max), 4)))
            }
            Control::Duration => {
                DurationText::parse(trimmed)?;
                Ok(Some(Text(trimmed.to_string())))
            }
            _ if !done && self.waits_until_done() => Ok(None),
            Control::Text { optional: true, .. } if trimmed.is_empty() => {
                Ok(Some(SettingValue::Unset))
            }
            // Spaces can matter here: a prompt separator, say.
            _ => Ok(Some(Text(text.to_string()))),
        }
    }

    /// The value one step up or down: the next number, or the next option.
    pub fn step(&self, value: &SettingValue, up: bool) -> Option<SettingValue> {
        let cycle = |values: Vec<&str>| {
            let current = self.show(value);
            let at = values.iter().position(|v| *v == current)?;
            let next = if up { at + 1 } else { at + values.len() - 1 };
            Some(Text(values[next % values.len()].to_string()))
        };
        let (min, max, step, decimals) = match self.control {
            Control::Number {
                min,
                max,
                step,
                decimals,
            } => (min, max, step, decimals),
            Slider { min, max } => (min, max, 0.05, 2),
            Choice(options) => return cycle(options.iter().map(|(v, _)| *v).collect()),
            Control::Theme => return cycle(PRESET_NAMES.to_vec()),
            _ => return None,
        };
        let (min, max) = reach(min, max, value);
        let n = as_number(value)?;
        let n = if up { n + step } else { n - step };
        Some(self.number(n.clamp(min, max), decimals))
    }

    /// A number in the type this option takes.
    fn number(&self, n: f64, decimals: u8) -> SettingValue {
        match self.default() {
            SettingValue::Int(_) => SettingValue::Int(n.round() as i64),
            _ => SettingValue::Float(round(n, decimals)),
        }
    }

    const fn applies(mut self, applies: Applies) -> Self {
        self.applies = applies;
        self
    }

    const fn shown(mut self, shown: bool) -> Self {
        self.shown = shown;
        self
    }
}

fn as_number(value: &SettingValue) -> Option<f64> {
    match value {
        SettingValue::Int(i) => Some(*i as f64),
        SettingValue::Float(f) => Some(*f),
        _ => None,
    }
}

/// The range a control offers, stretched to a value the file already holds:
/// the file takes more than the window does, and + mustn't lower it.
fn reach(min: f64, max: f64, current: &SettingValue) -> (f64, f64) {
    as_number(current).map_or((min, max), |n| (min.min(n), max.max(n)))
}

/// What the window leaves to the file: lists of tables and runs of colors,
/// each of which would need an editor of its own.
pub struct FileOnly {
    pub section: Section,
    /// The header the file opens at, commented out or not.
    pub table: &'static str,
    pub label: &'static str,
    pub help: &'static str,
}

pub static FILE_ONLY: &[FileOnly] = &[
    FileOnly {
        section: Section::Appearance,
        table: "[colors]",
        label: "Individual colors",
        help: "Override the background, the cursor, the selection or any of the 16 ANSI colors",
    },
    FileOnly {
        section: Section::Terminal,
        table: "[[ssh.hosts]]",
        label: "SSH host accents",
        help: "Color a pane's border while it's connected to a matching host",
    },
    FileOnly {
        section: Section::Prompt,
        table: "[[prompt.segments]]",
        label: "Segments",
        help: "What the prompt shows, in what order and in which colors",
    },
    FileOnly {
        section: Section::Keys,
        table: "[keymap]",
        label: "Change a key",
        help: "Bind a keystroke to any action, or unbind a default",
    },
];

const fn row(
    section: Section,
    path: &'static [&'static str],
    label: &'static str,
    help: &'static str,
    control: Control,
    get: fn(&Config) -> SettingValue,
) -> Setting {
    Setting {
        section,
        path,
        label,
        help,
        control,
        applies: Applies::Live,
        shown: true,
        get,
    }
}

const fn number(min: f64, max: f64, step: f64, decimals: u8) -> Control {
    Control::Number {
        min,
        max,
        step,
        decimals,
    }
}

const fn text(placeholder: &'static str, optional: bool) -> Control {
    Control::Text {
        placeholder,
        optional,
    }
}

const OPEN_IN: Control = Control::Choice(&[("tab", "New tab"), ("split", "Split")]);
/// `validate` turns away anything dimmer.
const DIMMING: Control = Control::Slider {
    min: 0.05,
    max: 1.0,
};

use Applies::{NewSessions, NewWindows, NextLaunch};
use Control::{Choice, Slider, StringList, Toggle};
use Section::*;
use SettingValue::{Bool, List, Text};

pub static SETTINGS: &[Setting] = &[
    // --- Appearance ---
    row(Appearance, &["font", "family"], "Family",
        "The terminal's font. Fallbacks are tried in order for characters it lacks, like CJK and emoji",
        Control::Font, |c| {
            let f = &c.font.family;
            if f.fallbacks().is_empty() {
                return Text(f.primary().to_string());
            }
            List(std::iter::once(f.primary().to_string()).chain(f.fallbacks().iter().cloned()).collect())
        }),
    row(Appearance, &["font", "size"], "Size", "In points",
        number(6.0, 72.0, 1.0, 1), |c| SettingValue::float(c.font.size)),
    row(Appearance, &["font", "line_height"], "Line height", "As a multiple of the font size",
        number(0.8, 3.0, 0.05, 2), |c| SettingValue::float(c.font.line_height)),
    row(Appearance, &["font", "weight"], "Weight", "How heavy normal text is drawn",
        Choice(&[("normal", "Normal"), ("medium", "Medium"), ("bold", "Bold")]), |c| name(c.font.weight)),
    row(Appearance, &["font", "ligatures"], "Ligatures", "Join sequences like -> and != where the font can",
        Toggle, |c| Bool(c.font.ligatures)),
    row(Appearance, &["colors", "follow_system"], "Follow the system",
        "Switch between a dark and a light theme as the system does",
        Toggle, |c| Bool(c.colors.follow_system)),
    row(Appearance, &["colors", "preset"], "Theme", "Point at a theme to preview it here, click to use it",
        Control::Theme, |c| Text(Theme::from_config(&c.colors).preset.to_string())),
    row(Appearance, &["colors", "preset_dark"], "Dark theme", "Used while following the system in dark mode",
        Control::ThemeMenu, |c| optional(&c.colors.preset_dark)),
    row(Appearance, &["colors", "preset_light"], "Light theme", "Used while following the system in light mode",
        Control::ThemeMenu, |c| optional(&c.colors.preset_light)),
    row(Appearance, &["cursor", "style"], "Shape", "Programs like vim can still set their own",
        Choice(&[("block", "Block"), ("bar", "Bar"), ("underline", "Underline")]), |c| name(c.cursor.style)),
    row(Appearance, &["cursor", "blink"], "Blink", "Blink the cursor while its pane has focus",
        Toggle, |c| Bool(c.cursor.blink)),
    row(Appearance, &["cursor", "blink_interval"], "Blink interval", "Milliseconds on, then as many off",
        number(100.0, 5000.0, 10.0, 0), |c| SettingValue::Int(c.cursor.blink_interval as i64)),
    row(Appearance, &["cursor", "unfocused"], "In unfocused panes", "How the cursor looks in a pane you aren't in",
        Choice(&[("hollow", "Hollow"), ("solid", "Solid"), ("hidden", "Hidden")]), |c| name(c.cursor.unfocused)),
    row(Appearance, &["cursor", "thickness"], "Thickness", "Of the bar and underline shapes, as a share of a cell",
        Slider { min: 0.0, max: 1.0 }, |c| SettingValue::float(c.cursor.thickness)),
    row(Appearance, &["window", "opacity"], "Opacity", "Below 1.0 the window's background is see-through",
        Slider { min: 0.0, max: 1.0 }, |c| SettingValue::float(c.window.opacity)),
    row(Appearance, &["window", "blur"], "Blur", "Blur what's behind a see-through window",
        Toggle, |c| Bool(c.window.blur)),
    row(Appearance, &["window", "padding", "x"], "Horizontal padding", "Pixels between the text and the pane's sides",
        number(0.0, 100.0, 1.0, 0), |c| SettingValue::float(c.window.padding.x)),
    row(Appearance, &["window", "padding", "y"], "Vertical padding", "Pixels between the text and the pane's top and bottom",
        number(0.0, 100.0, 1.0, 0), |c| SettingValue::float(c.window.padding.y)),
    row(Appearance, &["minimalist"], "Minimalist view",
        "Hide the drawer, status bar and tab bar together, whatever their own settings say",
        Toggle, |c| Bool(c.minimalist)),
    row(Appearance, &["window", "titlebar"], "Titlebar", "Hidden leaves only the window buttons, over the terminal",
        Choice(&[("native", "Native"), ("hidden", "Hidden")]), |c| name(c.window.titlebar))
        .applies(NewWindows)
        // Linux always uses the compositor's.
        .shown(cfg!(target_os = "macos")),

    // --- Terminal ---
    row(Terminal, &["shell", "program"], "Shell", "The program each pane runs",
        text("$SHELL", true), |c| optional(&c.shell.program)).applies(NewSessions),
    row(Terminal, &["shell", "args"], "Arguments", "Passed to the shell; -l makes it a login shell",
        StringList, |c| List(c.shell.args.clone())).applies(NewSessions),
    row(Terminal, &["shell", "scrollback"], "Scrollback", "Lines of output each pane keeps",
        number(0.0, 1_000_000.0, 1000.0, 0), |c| SettingValue::Int(c.shell.scrollback as i64)),
    row(Terminal, &["shell", "option_as_meta"], "Option as Meta", "Left and right currently behave like both",
        Choice(&[("none", "None"), ("left", "Left"), ("right", "Right"), ("both", "Both")]),
        |c| name(c.shell.option_as_meta)),
    row(Terminal, &["shell", "kitty_keyboard"], "Kitty keyboard protocol",
        "Let programs like Neovim and Helix ask for every key and modifier",
        Toggle, |c| Bool(c.shell.kitty_keyboard)),
    row(Terminal, &["shell", "integration"], "Shell integration",
        "Command markers and silent cd from the file tree. Works with your own prompt",
        Toggle, |c| Bool(c.shell.integration)).applies(NewSessions),
    row(Terminal, &["bell"], "Bell", "What a program ringing the bell does",
        Choice(&[("none", "Nothing"), ("sound", "Sound"), ("visual", "Flash")]), |c| name(c.bell)),
    row(Terminal, &["copy_on_select"], "Copy on select", "Selecting with the mouse copies to the clipboard",
        Toggle, |c| Bool(c.copy_on_select)),
    row(Terminal, &["images", "enabled"], "Inline images", "Draw the images programs send (kitty, iTerm2 and sixel)",
        Toggle, |c| Bool(c.images.enabled)),
    row(Terminal, &["images", "memory_limit"], "Image memory", "Megabytes of decoded images each pane keeps",
        number(1.0, 4096.0, 16.0, 0), |c| SettingValue::Int(c.images.memory_limit as i64)),

    // --- Tabs & panes ---
    row(Tabs, &["tabs", "enabled"], "Tab bar", "Show the tab bar",
        Toggle, |c| Bool(c.tabs.enabled)),
    row(Tabs, &["tabs", "show_numbers"], "Tab numbers", "A small position number on each tab",
        Toggle, |c| Bool(c.tabs.show_numbers)),
    row(Tabs, &["tabs", "close_last"], "Closing the last tab", "Closes its workspace, or leaves a fresh tab in your home directory",
        Choice(&[("workspace", "Closes the workspace"), ("new_tab", "Opens a new tab")]), |c| name(c.tabs.close_last)),
    row(Tabs, &["window", "new_tab_directory"], "New tabs start in", "The directory cmd-t opens in",
        Choice(&[("pwd", "Current directory"), ("home", "Home directory")]), |c| name(c.window.new_tab_directory)),
    row(Tabs, &["window", "inactive_pane_opacity"], "Inactive panes", "Dim the panes you aren't in; 1.0 doesn't",
        DIMMING, |c| SettingValue::float(c.window.inactive_pane_opacity)),
    row(Tabs, &["window", "inactive_window_opacity"], "Inactive window", "Dim the window while another app is active",
        DIMMING, |c| SettingValue::float(c.window.inactive_window_opacity)),

    // --- Status bar ---
    row(StatusBar, &["status_bar", "enabled"], "Status bar", "Show the directory, git branch and current tab",
        Toggle, |c| Bool(c.status_bar.enabled)),
    row(StatusBar, &["status_bar", "position"], "Position", "Where the bar sits in the window",
        Choice(&[("top", "Top"), ("bottom", "Bottom")]), |c| name(c.status_bar.position)),
    row(StatusBar, &["status_bar", "tab"], "Current tab", "Shown beside the workspace as its number (2/5) or its name",
        Choice(&[("number", "Number"), ("name", "Name")]), |c| name(c.status_bar.tab)),

    // --- File tree ---
    row(FileTree, &["tree", "open_on_startup"], "Show on startup", "Off starts with the drawer hidden; cmd-b shows it",
        Toggle, |c| Bool(c.tree.open_on_startup)).applies(NewWindows),
    row(FileTree, &["tree", "width"], "Width", "Of the drawer, in pixels",
        number(160.0, 1000.0, 10.0, 0), |c| SettingValue::float(c.tree.width)),
    row(FileTree, &["tree", "height"], "Height", "Percent of the drawer for the tree; workspaces get the rest",
        number(10.0, 90.0, 5.0, 0), |c| SettingValue::float(c.tree.height)),
    row(FileTree, &["tree", "indent"], "Indent", "Pixels each level moves in",
        number(0.0, 64.0, 1.0, 0), |c| SettingValue::float(c.tree.indent)),
    row(FileTree, &["tree", "icons"], "Icons", "Nerd Font icons beside files and folders",
        Toggle, |c| Bool(c.tree.icons)),
    row(FileTree, &["tree", "show_hidden"], "Hidden files", "List files whose names start with a dot",
        Toggle, |c| Bool(c.tree.show_hidden)).applies(NewWindows),
    row(FileTree, &["tree", "respect_gitignore"], "Dim ignored files", "Fade what .gitignore excludes",
        Toggle, |c| Bool(c.tree.respect_gitignore)),
    row(FileTree, &["tree", "git_status"], "Git colors", "Color files by their state: modified, added, untracked",
        Toggle, |c| Bool(c.tree.git_status)),
    row(FileTree, &["tree", "follow_cwd"], "Follow the shell", "Move the tree along when the shell changes directory",
        Toggle, |c| Bool(c.tree.follow_cwd)),

    // --- Workspaces ---
    row(Workspaces, &["workspaces", "persist_sessions"], "Keep shells running",
        "Pinned workspaces' shells carry on after you quit, and the next launch reattaches",
        Toggle, |c| Bool(c.workspaces.persist_sessions)).applies(NewWindows),
    row(Workspaces, &["workspaces", "auto_pin"], "Pin new workspaces", "So they survive a restart without a trip to the panel",
        Toggle, |c| Bool(c.workspaces.auto_pin)),
    row(Workspaces, &["workspaces", "run_startup_commands"], "Run startup commands", "When a pinned workspace is restored",
        Toggle, |c| Bool(c.workspaces.run_startup_commands)),
    row(Workspaces, &["workspaces", "startup_timeout"], "Startup timeout", "Skip a pane's command if its shell isn't ready in this long",
        Control::Duration, |c| duration(c.workspaces.startup_timeout.0)),

    // --- Commands ---
    row(Commands, &["commands", "track"], "Command log", "Feeds the status bar, tab dots, history and the failure gutter",
        Toggle, |c| Bool(c.commands.track)),
    row(Commands, &["commands", "emit_cmdline"], "Record command text", "So history and notifications can name the command. Kept in memory only",
        Toggle, |c| Bool(c.commands.emit_cmdline)).applies(NewSessions),
    row(Commands, &["commands", "max_entries"], "Log length", "Commands each pane remembers",
        number(1.0, 100_000.0, 100.0, 0), |c| SettingValue::Int(c.commands.max_entries as i64)).applies(NewSessions),
    row(Commands, &["notifications", "enabled"], "Notifications", "Say when a command finishes in a pane you aren't watching",
        Toggle, |c| Bool(c.notifications.enabled)),
    row(Commands, &["notifications", "min_duration"], "Only after", "Commands quicker than this don't notify",
        Control::Duration, |c| duration(c.notifications.min_duration.0)),
    row(Commands, &["notifications", "only_when_unfocused"], "Only when unfocused", "Stay quiet about the pane you're looking at",
        Toggle, |c| Bool(c.notifications.only_when_unfocused)),
    row(Commands, &["notifications", "on_failure_always"], "Always on failure", "A failed command notifies however quick it was",
        Toggle, |c| Bool(c.notifications.on_failure_always)),
    row(Commands, &["notifications", "passthrough_osc9"], "From programs", "Let programs post notifications of their own (OSC 9 and 777)",
        Toggle, |c| Bool(c.notifications.passthrough_osc9)),

    // --- Editor & preview ---
    row(Editor, &["editor", "open_in"], "Open files in", "When the focused pane is busy and can't take them",
        OPEN_IN, |c| name(c.editor.open_in)),
    row(Editor, &["editor", "open_at_line"], "Editor command", "For editors OmniPTY can't open at a line by itself",
        text("myeditor --line {line} {path}", true), |c| optional(&c.editor.open_at_line)),
    row(Editor, &["markdown", "preview_in"], "Open Markdown in", "Where a rendered preview opens",
        OPEN_IN, |c| name(c.markdown.preview_in)),
    row(Editor, &["images", "preview_in"], "Open images in", "Where a picture opened from the tree is shown",
        OPEN_IN, |c| name(c.images.preview_in)),

    // --- Prompt ---
    row(Prompt, &["prompt", "enabled"], "OmniPTY prompt", "A powerline prompt for zsh and bash. Off keeps your own",
        Toggle, |c| Bool(c.prompt.enabled)).applies(NewSessions),
    row(Prompt, &["prompt", "separator"], "Separator", "Drawn between segments",
        text("", false), |c| Text(c.prompt.separator.clone())).applies(NewSessions),
    row(Prompt, &["prompt", "end"], "End", "Drawn after the last segment",
        text("", false), |c| Text(c.prompt.end.clone())).applies(NewSessions),
    row(Prompt, &["prompt", "newline_before_input"], "Input on its own line", "Type on the line under the prompt",
        Toggle, |c| Bool(c.prompt.newline_before_input)).applies(NewSessions),

    // --- Privacy ---
    row(Privacy, &["crash_reports", "enabled"], "Crash reports",
        "Send the developer the stack trace, version and OS, and a ping each start and stop. Never anything in your terminal",
        Toggle, |c| Bool(c.crash_reports.enabled)).applies(NextLaunch),
];

/// Whether colors are set one by one, over the theme.
pub fn has_overrides(colors: &ColorsConfig) -> bool {
    *colors
        != ColorsConfig {
            preset: colors.preset.clone(),
            preset_dark: colors.preset_dark.clone(),
            preset_light: colors.preset_light.clone(),
            follow_system: colors.follow_system,
            ..Default::default()
        }
}

/// Whether every word of `query` is somewhere in `text`.
pub fn mentions(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|w| text.contains(w))
}

/// Rows about `query`: by label, description or TOML key, and failing those
/// a fuzzy match on the label. Fuzzy over descriptions would match nearly
/// everything.
pub fn search(query: &str) -> Vec<usize> {
    let find = |matches: &dyn Fn(&Setting) -> bool| -> Vec<usize> {
        let shown = SETTINGS.iter().enumerate().filter(|(_, s)| s.shown);
        shown
            .filter(|(_, s)| matches(s))
            .map(|(ix, _)| ix)
            .collect()
    };
    let found = find(&|s| {
        let (section, group, key) = (s.section.title(), s.group(), s.path.join("."));
        mentions(
            &format!("{section} {group} {} {} {key}", s.label, s.help),
            query,
        )
    });
    if found.is_empty() {
        return find(&|s| fuzzy_match(query, s.label).is_some());
    }
    found
}

/// An enum's spelling in the file, from the same serde names that parse it.
fn name(value: impl Serialize) -> SettingValue {
    match toml::Value::try_from(value) {
        Ok(toml::Value::String(s)) => Text(s),
        other => unreachable!("not a unit variant: {other:?}"),
    }
}

fn optional(value: &Option<String>) -> SettingValue {
    value.clone().map_or(SettingValue::Unset, Text)
}

/// The way people write it, in the largest unit that comes out whole.
fn duration(d: Duration) -> SettingValue {
    let (ms, secs) = (d.as_millis(), d.as_secs());
    Text(if ms < 1000 && ms > 0 {
        format!("{ms}ms")
    } else if !ms.is_multiple_of(1000) {
        format!("{}s", ms as f64 / 1000.0)
    } else if secs > 0 && secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs > 0 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use toml_edit::{DocumentMut, Item, TableLike};

    use super::super::write::write_key;
    use super::*;
    use crate::config::default_config_file;

    /// Options the window leaves to the file, as they appear in the template.
    const IN_FILE_ONLY: &[&str] = &[
        "keymap.",
        "prompt.segments.",
        "ssh.hosts.",
        "colors.background",
        "colors.foreground",
        "colors.cursor",
        "colors.selection_bg",
        "colors.selection_fg",
    ];

    fn parsed(setting: &Setting, value: &SettingValue) -> Config {
        let mut doc = DocumentMut::new();
        write_key(&mut doc, setting.path, value).unwrap();
        toml::from_str(&doc.to_string()).unwrap_or_else(|e| panic!("{doc}\n{e}"))
    }

    /// Every value a row can write parses, and comes back out of the field
    /// the row reads.
    #[test]
    fn rows_write_what_they_read() {
        for s in SETTINGS {
            let default = s.default();
            let others: Vec<SettingValue> = match s.control {
                Toggle => vec![Bool(default == Bool(false))],
                Choice(options) => {
                    let values: Vec<_> = options.iter().map(|(v, _)| Text(v.to_string())).collect();
                    assert!(
                        values.contains(&default),
                        "{:?}: {default:?} isn't offered",
                        s.path
                    );
                    values
                }
                Control::Theme | Control::ThemeMenu => {
                    PRESET_NAMES.iter().map(|p| Text(p.to_string())).collect()
                }
                Control::Number { min, max, .. } => {
                    let ends = [min, max].map(|n| s.number(n, 4));
                    let steps = [true, false].map(|up| s.step(&default, up).unwrap());
                    [ends, steps].concat()
                }
                Slider { min, max } => vec![SettingValue::Float(min), SettingValue::Float(max)],
                Control::Text { .. } => vec![Text("some text".into())],
                Control::Duration => ["250ms", "1.5s", "0s", "45s", "2m", "1h"]
                    .map(|d| Text(d.into()))
                    .to_vec(),
                Control::Font => vec![
                    Text("Menlo".into()),
                    List(vec!["Menlo".into(), "Emoji".into()]),
                ],
                StringList => vec![List(vec![]), List(vec!["-i".into(), "a, b".into()])],
            };
            for value in others.iter().chain([&default]) {
                assert_eq!(&(s.get)(&parsed(s, value)), value, "{:?}", s.path);
            }
        }
    }

    /// Leaf keys under `table`, inline tables' members included.
    fn leaves(table: &dyn TableLike, prefix: &str, out: &mut BTreeSet<String>) {
        for (key, item) in table.iter() {
            let path = format!("{prefix}{key}");
            match item {
                Item::ArrayOfTables(_) => {
                    out.insert(format!("{path}."));
                }
                _ => match item.as_table_like() {
                    Some(t) => leaves(t, &format!("{path}."), out),
                    None => {
                        out.insert(path);
                    }
                },
            }
        }
    }

    #[test]
    fn every_option_in_the_generated_config_has_a_row() {
        let text = default_config_file();
        let mut keys = BTreeSet::new();
        leaves(
            text.parse::<DocumentMut>().unwrap().as_table(),
            "",
            &mut keys,
        );
        // Options the template shows commented out, under whichever header —
        // itself possibly commented out — they'd be uncommented into.
        let mut table = String::new();
        for line in text.lines() {
            let (commented, body) = match line.strip_prefix('#') {
                Some(rest) => (true, rest.trim_start()),
                None => (false, line),
            };
            if let Some(header) = body.strip_prefix('[') {
                let name = header.trim_start_matches('[').split(']').next().unwrap();
                table = format!("{name}.");
            } else if commented && let Some((key, _)) = body.split_once(" = ") {
                let key = key.trim().trim_matches('"');
                if !key.contains(' ') {
                    keys.insert(format!("{table}{key}"));
                }
            }
        }
        for expected in [
            "bell",
            "window.padding.y",
            "shell.program",
            "crash_reports.enabled",
        ] {
            assert!(
                keys.contains(expected),
                "the walk missed {expected}: {keys:?}"
            );
        }

        let rows: BTreeSet<String> = SETTINGS.iter().map(|s| s.path.join(".")).collect();
        assert_eq!(rows.len(), SETTINGS.len(), "two rows for one key");
        for key in &keys {
            assert!(
                rows.contains(key) || IN_FILE_ONLY.iter().any(|f| key.starts_with(f)),
                "{key} is in the generated config but not in settings/meta.rs"
            );
        }
        for row in &rows {
            assert!(keys.contains(row), "{row} isn't in the generated config");
        }
        for f in FILE_ONLY {
            assert!(
                text.contains(f.table),
                "{} isn't in the generated config",
                f.table
            );
        }
    }

    fn setting(key: &str) -> &'static Setting {
        SETTINGS.iter().find(|s| s.path.join(".") == key).unwrap()
    }

    #[test]
    fn typed_text_waits_until_it_makes_sense() {
        let parse = |key, text, done| {
            let s = setting(key);
            s.parse(text, &s.default(), done)
        };
        let size = "font.size";
        assert_eq!(
            parse(size, "14", false),
            Ok(Some(SettingValue::Float(14.0)))
        );
        assert_eq!(
            parse(size, "1", false),
            Ok(None),
            "could be on the way to 14"
        );
        assert_eq!(parse(size, "1", true), Ok(Some(SettingValue::Float(6.0))));
        assert!(parse(size, "big", true).is_err());
        assert!(parse(size, "inf", true).is_err());
        assert_eq!(
            parse("shell.program", " ", true),
            Ok(Some(SettingValue::Unset))
        );
        assert_eq!(
            parse("prompt.separator", " ", true),
            Ok(Some(Text(" ".into())))
        );
        assert!(parse("notifications.min_duration", "soon", true).is_err());
    }

    #[test]
    fn a_pause_never_saves_half_a_value_that_does_harm() {
        for (key, half, whole) in [
            ("shell.scrollback", "5", SettingValue::Int(5)),
            ("images.memory_limit", "2", SettingValue::Int(2)),
            ("shell.program", "/bin/z", Text("/bin/z".into())),
            ("shell.program", "", SettingValue::Unset),
            ("editor.open_at_line", "my", Text("my".into())),
        ] {
            let s = setting(key);
            assert_eq!(s.parse(half, &s.default(), false), Ok(None), "{key}");
            assert_eq!(s.parse(half, &s.default(), true), Ok(Some(whole)), "{key}");
        }
    }

    #[test]
    fn a_value_past_the_windows_range_is_not_pulled_into_it() {
        let lines = setting("shell.scrollback");
        let five_million = SettingValue::Int(5_000_000);
        assert_eq!(lines.step(&five_million, true), Some(five_million.clone()));
        assert_eq!(
            lines.step(&five_million, false),
            Some(SettingValue::Int(4_999_000))
        );
        assert_eq!(
            lines.parse("4000000", &five_million, true),
            Ok(Some(SettingValue::Int(4_000_000)))
        );
        assert_eq!(
            lines.parse("4000000", &lines.default(), true),
            Ok(Some(SettingValue::Int(1_000_000))),
            "from inside the range, its end still holds"
        );
    }

    #[test]
    fn picking_the_current_theme_matters_only_under_overrides() {
        let theme = setting("colors.preset");
        let nord = Text("nord".into());
        let config = |text| toml::from_str::<Config>(text).unwrap();
        let plain = config("[colors]\npreset = \"nord\"\npreset_dark = \"lumon\"");
        assert!(!theme.changes(&plain, &nord));
        assert!(theme.changes(&plain, &Text("dracula".into())));
        let over = config("[colors]\npreset = \"nord\"\nbackground = \"#000011\"");
        assert!(theme.changes(&over, &nord));
        assert!(!setting("bell").changes(&over, &Text("none".into())));
    }

    #[test]
    fn steps_stay_clean_and_in_range() {
        let opacity = setting("window.opacity");
        assert_eq!(
            opacity.step(&SettingValue::Float(0.85), true),
            Some(SettingValue::Float(0.9))
        );
        assert_eq!(
            opacity.step(&SettingValue::Float(1.0), true),
            Some(SettingValue::Float(1.0))
        );
        assert_eq!(
            setting("bell").step(&Text("visual".into()), true),
            Some(Text("none".into()))
        );
        assert_eq!(
            setting("bell").step(&Text("none".into()), false),
            Some(Text("visual".into()))
        );
        assert_eq!(
            setting("font.size").show(&SettingValue::Float(14.0)),
            "14.0"
        );
        assert_eq!(
            setting("window.padding.x").show(&SettingValue::Float(12.5)),
            "12.5"
        );
    }

    #[test]
    fn search_finds_labels_descriptions_and_keys() {
        let found = |query| -> Vec<String> {
            search(query)
                .into_iter()
                .map(|ix| SETTINGS[ix].path.join("."))
                .collect()
        };
        assert!(found("opacity").contains(&"window.opacity".to_string()));
        assert_eq!(found("window.opacity"), ["window.opacity"]);
        assert!(found("gitignore").contains(&"tree.respect_gitignore".to_string()));
        assert!(
            found("lgtrs").contains(&"font.ligatures".to_string()),
            "fuzzy on the label"
        );
        assert!(found("zzzz").is_empty());
    }

    #[test]
    fn durations_read_the_way_people_write_them() {
        for (ms, expected) in [
            (0, "0s"),
            (250, "250ms"),
            (1500, "1.5s"),
            (30_000, "30s"),
            (90_000, "90s"),
            (120_000, "2m"),
            (3_600_000, "1h"),
        ] {
            assert_eq!(duration(Duration::from_millis(ms)), Text(expected.into()));
        }
    }
}
