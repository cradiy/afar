use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use afar_core::{
    backend::GpuMode,
    wayland::{
        Animations, Appearance, BlockOutFrom, ConfiguredOutput, DockAnimation,
        KeyboardWindowOperation, OutputModePreference, OutputScale, OutputVrr, ShadowStyle,
        TitlebarAlign, TitlebarButtonKind, TitlebarButtonSide, TitlebarButtonStyle, TitlebarColors,
        TitlebarIconSource, TitlebarStyle, TitlebarTheme, TouchpadGestureConfig, WaylandServer,
        WindowModeAction,
    },
};
use kdl::{KdlDocument, KdlNode, KdlValue};
use smithay::{
    input::keyboard::ModifiersState,
    utils::{Logical, Point, Size, Transform},
};

use crate::commands::{Direction, Shortcut};

mod chord;
mod document;
mod input;
mod keyboard;
pub(crate) use keyboard::Keyboard;
pub(crate) mod reload;
#[cfg(test)]
mod tests;
pub(crate) use chord::{Chord, Modifiers};

pub(crate) struct Startup {
    pub selection: FileSelection,
    pub settings: Settings,
}

pub const DEFAULT: &str = include_str!("default.kdl");
const MAX_FILE_SIZE: u64 = 1024 * 1024;
const MAX_INCLUDE_DEPTH: usize = 16;
const MAX_INCLUDED_FILES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OutputTarget {
    Direction(Direction),
    Name(std::sync::Arc<str>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Spawn(std::sync::Arc<[String]>),
    Window(Shortcut),
    Cycle { previous: bool },
    Switch { previous: bool },
    SwitchSpace(u32),
    StepSpace { previous: bool },
    FocusOutput(OutputTarget),
    WindowMoveToOutput(OutputTarget),
    ToggleScratchpad(std::sync::Arc<str>),
    WindowToggleScratchpad(std::sync::Arc<str>),
    TriggerGlobalShortcut {
        app_id: std::sync::Arc<str>,
        id: std::sync::Arc<str>,
    },
    ToggleOverview,
    ScreenshotRegion,
    ScreenshotScreen,
    ScreenshotWindow,
    ToggleInhibition,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Binding {
    pub action: Action,
    pub allow_when_locked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Steps {
    pub normal: i32,
    pub fine: i32,
    pub fast: i32,
}
impl Steps {
    pub fn size(self, modifiers: &ModifiersState) -> i32 {
        if modifiers.ctrl {
            self.fine
        } else if modifiers.shift {
            self.fast
        } else {
            self.normal
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Cursor {
    pub theme: Option<String>,
    pub size: Option<u32>,
    pub hide_when_typing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pointer {
    pub move_modifier: Modifiers,
    pub resize_modifier: Modifiers,
    pub top_edge_maximize: bool,
    pub edge_threshold: i32,
    pub snap_distance: i32,
    pub focus_follows_mouse: bool,
    pub warp_mouse_to_focus: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Switcher {
    pub wrap: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LayoutKind {
    Floating,
    MasterStack,
    Scrolling,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Layout {
    pub selected: LayoutKind,
    pub master_ratio: f64,
    pub gap: i32,
    pub column_width: f64,
    pub column_gap: i32,
    pub padding: Padding,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Padding {
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct OutputDefaults {
    scale: Option<OutputScale>,
    transform: Option<Transform>,
    vrr: Option<OutputVrr>,
    allow_tearing: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColorScheme {
    Default,
    Dark,
    Light,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct PortalAppearance {
    pub color_scheme: Option<ColorScheme>,
    pub accent_color: Option<[f64; 3]>,
    pub high_contrast: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct EffectivePortalAppearance {
    pub color_scheme: u32,
    pub accent_color: [f64; 3],
    pub contrast: u32,
    pub reduced_motion: u32,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct GpuConfig {
    pub mode: GpuMode,
    pub render_device: Option<PathBuf>,
    pub offload: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Settings {
    source: std::sync::Arc<str>,
    pub autostart: bool,
    pub startup: std::sync::Arc<[std::sync::Arc<[String]>]>,
    pub gpu: GpuConfig,
    output_defaults: OutputDefaults,
    outputs: BTreeMap<String, ConfiguredOutput>,
    pub animations: Animations,
    pub appearance: Appearance,
    pub portal_appearance: PortalAppearance,
    pub shadow: ShadowStyle,
    pub titlebar: TitlebarStyle,
    pub bindings: BTreeMap<Chord, Binding>,
    pub steps: Steps,
    pub keyboard: Keyboard,
    pub cursor: Cursor,
    pub input: std::sync::Arc<afar_core::backend::InputConfiguration>,
    pub pointer: Pointer,
    pub switcher: Switcher,
    pub gestures: TouchpadGestureConfig,
    pub layout: Layout,
    pub width_presets: Vec<f64>,
    pub window_rules: Vec<WindowRuleEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowMatch {
    pub app_id: Option<String>,
    pub title: Option<String>,
}

impl WindowMatch {
    pub fn matches(&self, app_id: Option<&str>, title: Option<&str>) -> bool {
        if let Some(pattern) = self.app_id.as_deref()
            && !app_id.is_some_and(|value| glob_match(pattern, value))
        {
            return false;
        }
        if let Some(pattern) = self.title.as_deref()
            && !title.is_some_and(|value| glob_match(pattern, value))
        {
            return false;
        }
        true
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    afar_core::wayland::glob_match(pattern, text)
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WindowRuleEntry {
    pub matcher: WindowMatch,
    pub rule: WindowRule,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct WindowRule {
    pub open_floating: Option<bool>,
    pub open_at_cursor: Option<bool>,
    pub tabbed: Option<bool>,
    pub titlebar: Option<bool>,
    pub block_out_from: Option<BlockOutFrom>,
    pub column_width: Option<f64>,
    pub focus_on_open: Option<bool>,
    pub always_on_top: Option<bool>,
    pub sticky: Option<bool>,
    pub scratchpad: Option<Option<std::sync::Arc<str>>>,
    pub open_maximized: Option<bool>,
    pub open_fullscreen: Option<bool>,
    pub open_on_space: Option<u32>,
    pub open_on_output: Option<std::sync::Arc<str>>,
    pub opacity: Option<f32>,
    pub focus_color: Option<[f32; 4]>,
    pub floating_size: Option<Size<i32, Logical>>,
}

impl WindowRule {
    pub(crate) fn has_initial_effect(&self) -> bool {
        self.open_floating.is_some()
            || self.open_at_cursor.is_some()
            || self.column_width.is_some()
            || self.focus_on_open.is_some()
            || self.always_on_top.is_some()
            || self.sticky.is_some()
            || self.scratchpad.is_some()
            || self.open_maximized.is_some()
            || self.open_fullscreen.is_some()
            || self.open_on_space.is_some()
            || self.open_on_output.is_some()
            || self.floating_size.is_some()
    }

    fn merge(&mut self, later: Self) {
        if later.open_floating.is_some() {
            self.open_floating = later.open_floating;
        }
        if later.open_at_cursor.is_some() {
            self.open_at_cursor = later.open_at_cursor;
        }
        if later.tabbed.is_some() {
            self.tabbed = later.tabbed;
        }
        if later.titlebar.is_some() {
            self.titlebar = later.titlebar;
        }
        if later.block_out_from.is_some() {
            self.block_out_from = later.block_out_from;
        }
        if later.column_width.is_some() {
            self.column_width = later.column_width;
        }
        if later.focus_on_open.is_some() {
            self.focus_on_open = later.focus_on_open;
        }
        if later.always_on_top.is_some() {
            self.always_on_top = later.always_on_top;
        }
        if later.sticky.is_some() {
            self.sticky = later.sticky;
        }
        if later.scratchpad.is_some() {
            self.scratchpad = later.scratchpad;
        }
        if later.open_maximized.is_some() {
            self.open_maximized = later.open_maximized;
        }
        if later.open_fullscreen.is_some() {
            self.open_fullscreen = later.open_fullscreen;
        }
        if later.open_on_space.is_some() {
            self.open_on_space = later.open_on_space;
        }
        if later.open_on_output.is_some() {
            self.open_on_output = later.open_on_output;
        }
        if later.opacity.is_some() {
            self.opacity = later.opacity;
        }
        if later.focus_color.is_some() {
            self.focus_color = later.focus_color;
        }
        if later.floating_size.is_some() {
            self.floating_size = later.floating_size;
        }
    }
}

pub(crate) fn matching_window_rule_in(
    rules: &[WindowRuleEntry],
    app_id: Option<&str>,
    title: Option<&str>,
) -> Option<WindowRule> {
    let mut merged = WindowRule::default();
    let mut matched = false;
    for entry in rules {
        if entry.matcher.matches(app_id, title) {
            merged.merge(entry.rule.clone());
            matched = true;
        }
    }
    matched.then_some(merged)
}

impl Settings {
    pub fn matching_window_rule(
        &self,
        app_id: Option<&str>,
        title: Option<&str>,
    ) -> Option<WindowRule> {
        matching_window_rule_in(&self.window_rules, app_id, title)
    }
}

#[derive(Debug)]
pub(crate) struct Error {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub message: String,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}:{}: {}",
            self.path.display(),
            self.line,
            self.column,
            self.message
        )
    }
}
impl std::error::Error for Error {}

fn error(path: &Path, source: &str, offset: usize, message: impl Into<String>) -> Error {
    let before = &source[..offset.min(source.len())];
    Error {
        path: path.into(),
        line: before.bytes().filter(|b| *b == b'\n').count() + 1,
        column: before.rsplit('\n').next().unwrap().chars().count() + 1,
        message: message.into(),
    }
}

impl Settings {
    pub fn defaults() -> Self {
        let document = DEFAULT
            .parse::<KdlDocument>()
            .expect("built-in KDL must parse");
        let reader = Reader {
            path: Path::new("<built-in>"),
            source: DEFAULT,
        };
        let section = |name| {
            reader
                .children(document.get(name).expect("built-in section must exist"))
                .unwrap()
        };
        let operation = reader
            .children(section("keyboard").get("operation").unwrap())
            .unwrap();
        let pointer = section("pointer");
        let switcher = section("switcher");
        let layout = section("layout");
        let master_stack = reader
            .children(layout.get("master-stack").unwrap())
            .unwrap();
        let scrolling = reader.children(layout.get("scrolling").unwrap()).unwrap();
        let mut padding = Padding::default();
        reader
            .padding(layout.get("padding").unwrap(), &mut padding)
            .unwrap();
        let mut appearance = Appearance::default();
        let mut portal_appearance = PortalAppearance::default();
        let mut shadow = ShadowStyle::default();
        let mut titlebar = TitlebarStyle::default();
        reader
            .appearance(
                document.get("appearance").unwrap(),
                &mut appearance,
                &mut portal_appearance,
                &mut shadow,
                &mut titlebar,
            )
            .unwrap();
        let mut gestures = TouchpadGestureConfig::default();
        reader
            .gestures(document.get("gestures").unwrap(), &mut gestures)
            .unwrap();
        let mut settings = Self {
            source: DEFAULT.into(),
            autostart: reader.boolean(document.get("autostart").unwrap()).unwrap(),
            startup: Default::default(),
            gpu: GpuConfig::default(),
            output_defaults: OutputDefaults::default(),
            outputs: BTreeMap::new(),
            animations: reader
                .animations(document.get("animations").unwrap(), Animations::default())
                .unwrap(),
            window_rules: Vec::new(),
            width_presets: reader
                .width_presets(scrolling.get("width-presets").unwrap())
                .unwrap(),
            appearance,
            portal_appearance,
            shadow,
            titlebar,
            bindings: BTreeMap::new(),
            cursor: Cursor::default(),
            input: Default::default(),
            keyboard: Keyboard {
                keymap: None,
                repeat_delay: reader
                    .repeat_value(section("keyboard").get("repeat-delay").unwrap())
                    .unwrap(),
                repeat_rate: reader
                    .repeat_value(section("keyboard").get("repeat-rate").unwrap())
                    .unwrap(),
            },
            steps: Steps {
                normal: reader.positive(operation.get("step").unwrap()).unwrap(),
                fine: reader
                    .positive(operation.get("fine-step").unwrap())
                    .unwrap(),
                fast: reader
                    .positive(operation.get("fast-step").unwrap())
                    .unwrap(),
            },
            pointer: Pointer {
                move_modifier: reader
                    .modifier(pointer.get("move-modifier").unwrap())
                    .unwrap(),
                resize_modifier: reader
                    .modifier(pointer.get("resize-modifier").unwrap())
                    .unwrap(),
                top_edge_maximize: reader
                    .boolean(pointer.get("top-edge-maximize").unwrap())
                    .unwrap(),
                edge_threshold: reader
                    .positive(pointer.get("edge-threshold").unwrap())
                    .unwrap(),
                snap_distance: reader
                    .int_range(
                        pointer.get("snap-distance").unwrap(),
                        0,
                        48,
                        "pointer snap-distance must be an integer from 0 to 48",
                    )
                    .unwrap(),
                focus_follows_mouse: false,
                warp_mouse_to_focus: false,
            },
            switcher: Switcher {
                wrap: reader.boolean(switcher.get("wrap").unwrap()).unwrap(),
            },
            gestures,
            layout: Layout {
                selected: reader.layout_kind(layout.get("default").unwrap()).unwrap(),
                master_ratio: reader
                    .ratio(master_stack.get("master-ratio").unwrap())
                    .unwrap(),
                gap: reader
                    .nonnegative(master_stack.get("gap").unwrap())
                    .unwrap(),
                column_width: reader
                    .column_ratio(scrolling.get("column-width").unwrap())
                    .unwrap(),
                column_gap: reader.nonnegative(scrolling.get("gap").unwrap()).unwrap(),
                padding,
            },
        };
        settings
            .bindings(&reader, section("bindings"))
            .expect("built-in bindings must be valid");
        settings
    }

    pub fn parse(path: &Path, source: &str) -> Result<Self, Error> {
        Self::parse_with_watched(path, source).0
    }

    pub(super) fn parse_with_watched(path: &Path, source: &str) -> (Result<Self, Error>, Vec<PathBuf>) {
        let mut settings = Self::defaults();
        let mut ctx = IncludeContext::new(path);
        let result = settings.apply_file(path, source, &mut ctx).map(|()| {
            settings.startup = ctx.startup.into();
            settings.outputs = ctx.outputs;
            settings.source = source.into();
            settings
        });
        (result, ctx.watched)
    }

    pub fn effective_portal_appearance(&self) -> EffectivePortalAppearance {
        let color_scheme = match self.portal_appearance.color_scheme {
            Some(ColorScheme::Default) => 0,
            Some(ColorScheme::Dark) => 1,
            Some(ColorScheme::Light) => 2,
            None => match self.titlebar.theme {
                TitlebarTheme::Dark => 1,
                TitlebarTheme::Light => 2,
            },
        };
        let accent_color = self.portal_appearance.accent_color.unwrap_or_else(|| {
            let [r, g, b, a] = self.appearance.focus_color;
            if a > 0.0 {
                [
                    (f64::from(r) / f64::from(a)).clamp(0.0, 1.0),
                    (f64::from(g) / f64::from(a)).clamp(0.0, 1.0),
                    (f64::from(b) / f64::from(a)).clamp(0.0, 1.0),
                ]
            } else {
                [0.0, 0.0, 0.0]
            }
        });
        EffectivePortalAppearance {
            color_scheme,
            accent_color,
            contrast: u32::from(self.portal_appearance.high_contrast),
            reduced_motion: u32::from(!self.animations.enabled()),
        }
    }

    pub fn configured_output(&self, name: &str) -> ConfiguredOutput {
        let named = self.outputs.get(name).copied().unwrap_or_default();
        ConfiguredOutput {
            scale: named.scale.or(self.output_defaults.scale),
            transform: named.transform.or(self.output_defaults.transform),
            vrr: named.vrr.or(self.output_defaults.vrr),
            allow_tearing: named.allow_tearing.or(self.output_defaults.allow_tearing),
            ..named
        }
    }

    pub fn configured_outputs(&self, server: &WaylandServer) -> BTreeMap<String, ConfiguredOutput> {
        server
            .outputs()
            .map(|(output, _)| {
                let name = output.name();
                let configured = self.configured_output(&name);
                (name, configured)
            })
            .collect()
    }

    fn apply_file(
        &mut self,
        path: &Path,
        source: &str,
        ctx: &mut IncludeContext,
    ) -> Result<(), Error> {
        let document = source.parse::<KdlDocument>().map_err(|err| {
            let diagnostic = &err.diagnostics[0];
            error(
                path,
                source,
                diagnostic.span.offset(),
                diagnostic.to_string(),
            )
        })?;
        let reader = Reader { path, source };
        let mut file_outputs = HashSet::new();
        let mut sections = HashSet::new();
        for node in document.nodes() {
            if node.name().value() == "include" {
                reader.shape(node, 1, &["optional"], false)?;
                let raw = node
                    .get(0)
                    .and_then(KdlValue::as_string)
                    .filter(|text| !text.is_empty() && !text.contains('\0'))
                    .ok_or_else(|| {
                        reader.error(
                            node,
                            "include path must be a nonempty string without NUL",
                        )
                    })?;
                let optional = match node.get("optional") {
                    None => false,
                    Some(_) => reader.property_bool(node, "optional")?,
                };
                if ctx.stack.len() > MAX_INCLUDE_DEPTH {
                    return reader.fail(node, "include nesting depth exceeds maximum of 16");
                }
                if ctx.included_count >= MAX_INCLUDED_FILES {
                    return reader.fail(node, "included file count exceeds maximum of 64");
                }
                let target = resolve_include_path(path, raw);
                ctx.record_watch(&target);
                if ctx.is_active(&target) {
                    return reader.fail(
                        node,
                        format!("cyclic include detected: {}", target.display()),
                    );
                }
                let included_source = match read_regular_file(&target) {
                    Ok(text) => text,
                    Err(err) if err.kind() == io::ErrorKind::NotFound && optional => continue,
                    Err(err) => {
                        return reader.fail(
                            node,
                            format!("cannot read include {}: {err}", target.display()),
                        );
                    }
                };
                ctx.included_count += 1;
                ctx.push(&target);
                let result = self.apply_file(&target, &included_source, ctx);
                ctx.pop();
                result?;
                continue;
            }
            if node.name().value() == "output" {
                reader.shape(node, 1, &[], true)?;
                let name = node
                    .get(0)
                    .and_then(KdlValue::as_string)
                    .filter(|name| !name.is_empty() && !name.contains('\0'))
                    .ok_or_else(|| {
                        reader.error(node, "expected a nonempty output name without NUL")
                    })?;
                let configured = reader.output(node)?;
                if !file_outputs.insert(name.to_owned()) {
                    return reader.fail(node, "duplicate output name");
                }
                ctx.outputs.insert(name.to_owned(), configured);
                continue;
            }
            if node.name().value() == "spawn-at-startup" {
                ctx.startup.push(reader.spawn(node)?);
                continue;
            }
            if !sections.insert(node.name().value()) {
                return reader.fail(node, "duplicate setting or section");
            }
            if node.name().value() == "autostart" {
                self.autostart = reader.boolean(node)?;
                continue;
            }
            reader.shape(node, 0, &[], true)?;
            let children = reader.children(node)?;
            match node.name().value() {
                "gpu" => reader.gpu(children, &mut self.gpu)?,
                "output-defaults" => reader.merge_output_defaults(node, &mut self.output_defaults)?,
                "window-rules" => {
                    for rule in children.nodes() {
                        if rule.name().value() != "rule" {
                            return reader.fail(rule, "expected a window rule");
                        }
                        reader.shape(rule, 0, &["app-id", "title"], true)?;
                        let property = |name| {
                            rule.get(name)
                                .map(|value| {
                                    value
                                        .as_string()
                                        .filter(|text| !text.is_empty())
                                        .map(str::to_owned)
                                        .ok_or_else(|| {
                                            reader.error(
                                                rule,
                                                format!("expected a nonempty {name} string"),
                                            )
                                        })
                                })
                                .transpose()
                        };
                        let matcher = WindowMatch {
                            app_id: property("app-id")?,
                            title: property("title")?,
                        };
                        if matcher.app_id.is_none() && matcher.title.is_none() {
                            return reader
                                .fail(rule, "expected at least one of app-id or title");
                        }
                        let parameters = reader.children(rule)?;
                        reader.unique(parameters)?;
                        if parameters.nodes().is_empty() {
                            return reader.fail(rule, "expected at least one window rule setting");
                        }
                        let mut value = WindowRule::default();
                        for parameter in parameters.nodes() {
                            match parameter.name().value() {
                                "open-floating" => {
                                    value.open_floating = Some(reader.boolean(parameter)?)
                                }
                                "open-at-cursor" => {
                                    value.open_at_cursor = Some(reader.boolean(parameter)?)
                                }
                                "tabbed" => value.tabbed = Some(reader.boolean(parameter)?),
                                "titlebar" => value.titlebar = Some(reader.boolean(parameter)?),
                                "block-out-from" => {
                                    value.block_out_from = Some(match reader.string(parameter)? {
                                        "none" => BlockOutFrom::None,
                                        "screencast" => BlockOutFrom::Screencast,
                                        "screen-capture" => BlockOutFrom::ScreenCapture,
                                        _ => {
                                            return reader.fail(
                                                parameter,
                                                "block-out-from must be none, screencast, or screen-capture",
                                            );
                                        }
                                    })
                                }
                                "focus-on-open" => {
                                    value.focus_on_open = Some(reader.boolean(parameter)?)
                                }
                                "always-on-top" => {
                                    value.always_on_top = Some(reader.boolean(parameter)?)
                                }
                                "sticky" => value.sticky = Some(reader.boolean(parameter)?),
                                "scratchpad" => {
                                    reader.shape(parameter, 1, &[], false)?;
                                    let entry = parameter.get(0);
                                    if let Some(enabled) = entry.and_then(KdlValue::as_bool) {
                                        value.scratchpad =
                                            Some(enabled.then(|| std::sync::Arc::from("default")));
                                    } else if let Some(name) = entry
                                        .and_then(KdlValue::as_string)
                                        .filter(|text| !text.is_empty())
                                    {
                                        value.scratchpad = Some(Some(std::sync::Arc::from(name)));
                                    } else {
                                        return reader.fail(
                                            parameter,
                                            "scratchpad must be #true, #false, or a nonempty scratchpad name",
                                        );
                                    }
                                }
                                "open-maximized" => {
                                    value.open_maximized = Some(reader.boolean(parameter)?)
                                }
                                "open-fullscreen" => {
                                    value.open_fullscreen = Some(reader.boolean(parameter)?)
                                }
                                "open-on-space" => {
                                    reader.shape(parameter, 1, &[], false)?;
                                    let slot = parameter
                                        .get(0)
                                        .and_then(KdlValue::as_integer)
                                        .and_then(|value| u32::try_from(value).ok())
                                        .filter(|slot| (1..=9).contains(slot))
                                        .ok_or_else(|| {
                                            reader.error(
                                                parameter,
                                                "open-on-space must be an integer between 1 and 9",
                                            )
                                        })?;
                                    value.open_on_space = Some(slot);
                                }
                                "open-on-output" => {
                                    let output_name = reader.string(parameter)?;
                                    if output_name.is_empty() || output_name.contains('\0') {
                                        return reader.fail(
                                            parameter,
                                            "open-on-output must be a nonempty output name without NUL",
                                        );
                                    }
                                    value.open_on_output = Some(std::sync::Arc::from(output_name));
                                }
                                "opacity" => {
                                    reader.shape(parameter, 1, &[], false)?;
                                    let opacity = parameter
                                        .get(0)
                                        .and_then(|v| {
                                            v.as_float()
                                                .or_else(|| v.as_integer().map(|n| n as f64))
                                        })
                                        .filter(|v| v.is_finite() && (0.05..=1.0).contains(v))
                                        .ok_or_else(|| {
                                            reader.error(
                                                parameter,
                                                "opacity must be a number between 0.05 and 1.0",
                                            )
                                        })?;
                                    value.opacity = Some(opacity as f32);
                                }
                                "focus-color" => {
                                    value.focus_color = Some(reader.color(parameter)?);
                                }
                                "column-width" => {
                                    value.column_width = Some(reader.column_ratio(parameter)?)
                                }
                                "floating-size" => {
                                    reader.shape(parameter, 0, &["width", "height"], false)?;
                                    let dimension = |name| {
                                        parameter
                                            .get(name)
                                            .and_then(KdlValue::as_integer)
                                            .and_then(|value| i32::try_from(value).ok())
                                            .filter(|value| *value > 0)
                                            .ok_or_else(|| {
                                                reader.error(
                                                    parameter,
                                                    format!("expected a positive 32-bit {name}"),
                                                )
                                            })
                                    };
                                    value.floating_size =
                                        Some((dimension("width")?, dimension("height")?).into());
                                }
                                _ => return reader.fail(parameter, "unknown window rule setting"),
                            }
                        }
                        if value.open_floating == Some(true) && value.column_width.is_some() {
                            return reader.fail(
                                rule,
                                "column-width cannot be combined with open-floating true",
                            );
                        }
                        if value.sticky == Some(true)
                            && (value.open_floating == Some(false) || value.column_width.is_some())
                        {
                            return reader.fail(
                                rule,
                                "sticky true requires floating placement and cannot be combined with open-floating false or column-width",
                            );
                        }
                        if value.open_at_cursor == Some(true)
                            && (value.open_floating == Some(false) || value.column_width.is_some())
                        {
                            return reader.fail(
                                rule,
                                "open-at-cursor true requires floating placement and cannot be combined with open-floating false or column-width",
                            );
                        }
                        let has_scratchpad = value.scratchpad.as_ref().is_some_and(Option::is_some);
                        if has_scratchpad
                            && (value.open_floating == Some(false)
                                || value.column_width.is_some()
                                || value.open_on_space.is_some()
                                || value.sticky == Some(true))
                        {
                            return reader.fail(
                                rule,
                                "scratchpad cannot be combined with open-floating false, column-width, open-on-space, or sticky true",
                            );
                        }
                        if value.open_maximized == Some(true)
                            && value.open_fullscreen == Some(true)
                        {
                            return reader.fail(
                                rule,
                                "open-maximized and open-fullscreen cannot both be true",
                            );
                        }
                        self.window_rules.push(WindowRuleEntry {
                            matcher,
                            rule: value,
                        });
                    }
                }
                "animations" => self.animations = reader.animations(node, self.animations)?,
                "appearance" => reader.appearance(
                    node,
                    &mut self.appearance,
                    &mut self.portal_appearance,
                    &mut self.shadow,
                    &mut self.titlebar,
                )?,
                "bindings" => self.bindings(&reader, children)?,
                "keyboard" => {
                    reader.unique(children)?;
                    for node in children.nodes() {
                        match node.name().value() {
                            "xkb" => {
                                self.keyboard.keymap = Some(reader.keymap(node)?);
                                continue;
                            }
                            "repeat-delay" => {
                                self.keyboard.repeat_delay = reader.repeat_value(node)?;
                                continue;
                            }
                            "repeat-rate" => {
                                self.keyboard.repeat_rate = reader.repeat_value(node)?;
                                continue;
                            }
                            "operation" => (),
                            _ => return reader.fail(node, "unknown keyboard node"),
                        }
                        reader.shape(node, 0, &[], true)?;
                        let children = reader.children(node)?;
                        reader.unique(children)?;
                        for node in children.nodes() {
                            let value = reader.positive(node)?;
                            match node.name().value() {
                                "step" => self.steps.normal = value,
                                "fine-step" => self.steps.fine = value,
                                "fast-step" => self.steps.fast = value,
                                _ => {
                                    return reader.fail(node, "unknown keyboard operation setting");
                                }
                            }
                        }
                    }
                }
                "cursor" => {
                    reader.unique(children)?;
                    for node in children.nodes() {
                        match node.name().value() {
                            "theme" => {
                                let name = reader.string(node)?;
                                if name.is_empty() || name.contains('\0') {
                                    return reader.fail(
                                        node,
                                        "cursor theme must be a nonempty string without NUL",
                                    );
                                }
                                self.cursor.theme = Some(name.to_owned());
                            }
                            "size" => {
                                self.cursor.size = Some(reader.int_range(
                                    node,
                                    1,
                                    256,
                                    "cursor size must be an integer from 1 to 256",
                                )? as u32);
                            }
                            "hide-when-typing" => {
                                self.cursor.hide_when_typing = reader.boolean(node)?;
                            }
                            _ => return reader.fail(node, "unknown cursor setting"),
                        }
                    }
                }
                "input" => self.input = reader.input(node)?,
                "pointer" => {
                    reader.unique(children)?;
                    for node in children.nodes() {
                        match node.name().value() {
                            "move-modifier" => {
                                self.pointer.move_modifier = reader.modifier(node)?
                            }
                            "resize-modifier" => {
                                self.pointer.resize_modifier = reader.modifier(node)?
                            }
                            "top-edge-maximize" => {
                                self.pointer.top_edge_maximize = reader.boolean(node)?
                            }
                            "edge-threshold" => {
                                self.pointer.edge_threshold = reader.positive(node)?
                            }
                            "snap-distance" => {
                                self.pointer.snap_distance = reader.int_range(
                                    node,
                                    0,
                                    48,
                                    "pointer snap-distance must be an integer from 0 to 48",
                                )?
                            }
                            "focus-follows-mouse" => {
                                self.pointer.focus_follows_mouse = reader.boolean(node)?
                            }
                            "warp-mouse-to-focus" => {
                                self.pointer.warp_mouse_to_focus = reader.boolean(node)?
                            }
                            _ => return reader.fail(node, "unknown pointer setting"),
                        }
                    }
                }
                "switcher" => {
                    reader.unique(children)?;
                    for node in children.nodes() {
                        match node.name().value() {
                            "wrap" => self.switcher.wrap = reader.boolean(node)?,
                            _ => return reader.fail(node, "unknown switcher setting"),
                        }
                    }
                }
                "gestures" => reader.gestures(node, &mut self.gestures)?,
                "layout" => {
                    reader.unique(children)?;
                    for node in children.nodes() {
                        match node.name().value() {
                            "default" => self.layout.selected = reader.layout_kind(node)?,
                            "padding" => reader.padding(node, &mut self.layout.padding)?,
                            "scrolling" => {
                                reader.shape(node, 0, &[], true)?;
                                let parameters = reader.children(node)?;
                                reader.unique(parameters)?;
                                for parameter in parameters.nodes() {
                                    match parameter.name().value() {
                                        "column-width" => {
                                            self.layout.column_width =
                                                reader.column_ratio(parameter)?
                                        }
                                        "width-presets" => {
                                            self.width_presets = reader.width_presets(parameter)?;
                                        }
                                        "gap" => {
                                            self.layout.column_gap =
                                                reader.nonnegative(parameter)?
                                        }
                                        _ => {
                                            return reader
                                                .fail(parameter, "unknown scrolling parameter");
                                        }
                                    }
                                }
                            }
                            "master-stack" => {
                                reader.shape(node, 0, &[], true)?;
                                let parameters = reader.children(node)?;
                                reader.unique(parameters)?;
                                for node in parameters.nodes() {
                                    match node.name().value() {
                                        "master-ratio" => {
                                            self.layout.master_ratio = reader.ratio(node)?
                                        }
                                        "gap" => self.layout.gap = reader.nonnegative(node)?,
                                        _ => {
                                            return reader
                                                .fail(node, "unknown master-stack setting");
                                        }
                                    }
                                }
                            }
                            _ => return reader.fail(node, "unknown layout setting"),
                        }
                    }
                }
                _ => return reader.fail(node, "unknown configuration section"),
            }
        }
        Ok(())
    }

    fn bindings(&mut self, reader: &Reader<'_>, document: &KdlDocument) -> Result<(), Error> {
        let mut seen = HashSet::new();
        for node in document.nodes() {
            let binding = node.name().value();
            if !matches!(binding, "bind" | "unbind") {
                return reader.fail(node, "expected bind or unbind");
            }
            let allow_properties: &[&str] = if binding == "bind" {
                &["allow-when-locked"]
            } else {
                &[]
            };
            reader.shape(node, 1, allow_properties, binding == "bind")?;
            let name = node
                .get(0)
                .and_then(KdlValue::as_string)
                .ok_or_else(|| reader.error(node, "expected a chord string"))?;
            let chord = Chord::parse(name).map_err(|message| reader.error(node, message))?;
            if !seen.insert(chord) {
                return reader.fail(node, "duplicate binding for the same chord");
            }
            if binding == "unbind" {
                self.bindings.remove(&chord);
                continue;
            }
            let allow_when_locked = match node.get("allow-when-locked") {
                None => false,
                Some(_) => node
                    .get("allow-when-locked")
                    .and_then(KdlValue::as_bool)
                    .ok_or_else(|| reader.error(node, "allow-when-locked must be a boolean"))?,
            };
            let children = reader.children(node)?;
            if children.nodes().len() != 1 {
                return reader.fail(node, "bind requires exactly one command");
            }
            let command = &children.nodes()[0];
            let action = reader.action(command)?;
            if allow_when_locked && !matches!(action, Action::Spawn(_)) {
                return reader.fail(node, "allow-when-locked is only supported for app.spawn");
            }
            if matches!(action, Action::Switch { .. }) && !chord.modifiers.can_switch() {
                return reader.fail(
                    node,
                    "focus.switch requires a held Ctrl, Alt, or Super modifier",
                );
            }
            self.bindings.insert(
                chord,
                Binding {
                    action,
                    allow_when_locked,
                },
            );
        }
        Ok(())
    }
}

struct Reader<'a> {
    path: &'a Path,
    source: &'a str,
}
impl Reader<'_> {
    fn error(&self, node: &KdlNode, message: impl Into<String>) -> Error {
        error(self.path, self.source, node.span().offset(), message)
    }
    fn fail<T>(&self, node: &KdlNode, message: impl Into<String>) -> Result<T, Error> {
        Err(self.error(node, message))
    }
    fn unique(&self, document: &KdlDocument) -> Result<(), Error> {
        let mut seen = HashSet::new();
        for node in document.nodes() {
            if !seen.insert(node.name().value()) {
                return self.fail(node, "duplicate setting or section");
            }
        }
        Ok(())
    }
    fn children<'a>(&self, node: &'a KdlNode) -> Result<&'a KdlDocument, Error> {
        node.children()
            .ok_or_else(|| self.error(node, "expected a child block"))
    }
    fn shape(
        &self,
        node: &KdlNode,
        arguments: usize,
        properties: &[&str],
        children: bool,
    ) -> Result<(), Error> {
        if node.ty().is_some() || node.entries().iter().any(|entry| entry.ty().is_some()) {
            return self.fail(node, "type annotations are not supported here");
        }
        if node
            .entries()
            .iter()
            .filter(|entry| entry.name().is_none())
            .count()
            != arguments
        {
            return self.fail(node, format!("expected {arguments} positional arguments"));
        }
        for entry in node.entries() {
            if let Some(name) = entry.name()
                && !properties.contains(&name.value())
            {
                return self.fail(node, format!("unknown property {:?}", name.value()));
            }
        }
        if children != node.children().is_some() {
            return self.fail(
                node,
                if children {
                    "expected a child block"
                } else {
                    "unexpected child block"
                },
            );
        }
        Ok(())
    }
    fn string<'a>(&self, node: &'a KdlNode) -> Result<&'a str, Error> {
        self.shape(node, 1, &[], false)?;
        node.get(0)
            .and_then(KdlValue::as_string)
            .ok_or_else(|| self.error(node, "expected a string"))
    }
    fn modifier(&self, node: &KdlNode) -> Result<Modifiers, Error> {
        Modifiers::parse(self.string(node)?).map_err(|message| self.error(node, message))
    }
    fn positive(&self, node: &KdlNode) -> Result<i32, Error> {
        self.shape(node, 1, &[], false)?;
        let value = node
            .get(0)
            .and_then(KdlValue::as_integer)
            .and_then(|value| i32::try_from(value).ok())
            .filter(|value| *value > 0);
        value.ok_or_else(|| self.error(node, "expected a positive 32-bit logical distance"))
    }
    fn boolean(&self, node: &KdlNode) -> Result<bool, Error> {
        self.shape(node, 1, &[], false)?;
        node.get(0)
            .and_then(KdlValue::as_bool)
            .ok_or_else(|| self.error(node, "expected #true or #false"))
    }

    fn nonnegative(&self, node: &KdlNode) -> Result<i32, Error> {
        self.shape(node, 1, &[], false)?;
        node.get(0)
            .and_then(KdlValue::as_integer)
            .and_then(|value| i32::try_from(value).ok())
            .filter(|value| *value >= 0)
            .ok_or_else(|| self.error(node, "expected a nonnegative 32-bit logical distance"))
    }

    fn gpu(&self, children: &KdlDocument, gpu: &mut GpuConfig) -> Result<(), Error> {
        let mut seen_mode = false;
        let mut seen_render_device = false;
        let mut offload = Vec::new();
        for child in children.nodes() {
            match child.name().value() {
                "mode" => {
                    if seen_mode {
                        return self.fail(child, "duplicate gpu mode");
                    }
                    seen_mode = true;
                    let value = self.string(child)?;
                    gpu.mode = value
                        .parse::<GpuMode>()
                        .map_err(|message| self.error(child, message))?;
                }
                "render-device" => {
                    if seen_render_device {
                        return self.fail(child, "duplicate gpu render-device");
                    }
                    seen_render_device = true;
                    let value = self.string(child)?;
                    let path = PathBuf::from(value);
                    if value.is_empty() || value.contains('\0') || !path.is_absolute() {
                        return self.fail(
                            child,
                            "gpu render-device must be an absolute path without NUL",
                        );
                    }
                    gpu.render_device = Some(path);
                }
                "offload" => {
                    if child.children().is_some() {
                        return self.fail(child, "unexpected child block");
                    }
                    let mut count = 0usize;
                    for entry in child.entries() {
                        if entry.name().is_some() {
                            return self.fail(child, "gpu offload takes positional app patterns");
                        }
                        let Some(pattern) = entry
                            .value()
                            .as_string()
                            .filter(|text| !text.is_empty() && !text.contains('\0'))
                        else {
                            return self.fail(
                                child,
                                "gpu offload patterns must be nonempty strings without NUL",
                            );
                        };
                        offload.push(pattern.to_owned());
                        count += 1;
                    }
                    if count == 0 {
                        return self.fail(child, "gpu offload requires at least one app pattern");
                    }
                }
                _ => return self.fail(child, "unknown gpu setting"),
            }
        }
        if !offload.is_empty() {
            gpu.offload = offload;
        }
        Ok(())
    }

    fn output(&self, node: &KdlNode) -> Result<ConfiguredOutput, Error> {
        let children = self.children(node)?;
        if children.nodes().is_empty() {
            return self.fail(node, "output requires at least one setting");
        }
        self.unique(children)?;
        let mut configured = ConfiguredOutput::default();
        for child in children.nodes() {
            match child.name().value() {
                "enabled" => configured.enabled = Some(self.boolean(child)?),
                "scale" => configured.scale = Some(self.output_scale(child)?),
                "mode" => configured.mode = Some(self.output_mode(child)?),
                "position" => configured.position = Some(self.output_position(child)?),
                "transform" => configured.transform = Some(self.output_transform(child)?),
                "vrr" => configured.vrr = Some(self.output_vrr(child)?),
                "allow-tearing" => configured.allow_tearing = Some(self.boolean(child)?),
                _ => return self.fail(child, "unknown output setting"),
            }
        }
        Ok(configured)
    }

    fn merge_output_defaults(
        &self,
        node: &KdlNode,
        defaults: &mut OutputDefaults,
    ) -> Result<(), Error> {
        let children = self.children(node)?;
        if children.nodes().is_empty() {
            return self.fail(node, "output-defaults requires at least one setting");
        }
        self.unique(children)?;
        for child in children.nodes() {
            match child.name().value() {
                "scale" => defaults.scale = Some(self.output_scale(child)?),
                "transform" => defaults.transform = Some(self.output_transform(child)?),
                "vrr" => defaults.vrr = Some(self.output_vrr(child)?),
                "allow-tearing" => defaults.allow_tearing = Some(self.boolean(child)?),
                _ => {
                    return self.fail(
                        child,
                        "expected scale, transform, vrr, or allow-tearing in output-defaults",
                    );
                }
            }
        }
        Ok(())
    }

    fn output_vrr(&self, node: &KdlNode) -> Result<OutputVrr, Error> {
        self.shape(node, 1, &[], false)?;
        let value = node.get(0);
        if let Some(flag) = value.and_then(KdlValue::as_bool) {
            return Ok(if flag { OutputVrr::On } else { OutputVrr::Off });
        }
        match value.and_then(KdlValue::as_string) {
            Some("off") => Ok(OutputVrr::Off),
            Some("on") => Ok(OutputVrr::On),
            Some("on-demand") => Ok(OutputVrr::OnDemand),
            _ => self.fail(
                node,
                "vrr must be #true, #false, \"on\", \"off\", or \"on-demand\"",
            ),
        }
    }

    fn output_scale(&self, node: &KdlNode) -> Result<OutputScale, Error> {
        self.shape(node, 1, &[], false)?;
        let value = node
            .get(0)
            .and_then(|value| {
                value
                    .as_float()
                    .or_else(|| value.as_integer().map(|value| value as f64))
            })
            .ok_or_else(|| self.error(node, "scale must be a number"))?;
        OutputScale::new(value).map_err(|error| self.error(node, error.to_string()))
    }

    fn output_mode(&self, node: &KdlNode) -> Result<OutputModePreference, Error> {
        let spec = self.string(node)?;
        let (dimensions, refresh) = match spec.split_once('@') {
            Some((dims, hz)) if !hz.contains('@') => {
                let hz: f64 = hz
                    .parse()
                    .ok()
                    .filter(|value: &f64| value.is_finite() && *value > 0.)
                    .ok_or_else(|| {
                        self.error(node, "mode refresh rate must be a finite positive number")
                    })?;
                let mhz = (hz * 1000.).round();
                if mhz < 1. || mhz > f64::from(i32::MAX) {
                    return self.fail(node, "mode refresh rate is out of range");
                }
                (dims, Some(mhz as i32))
            }
            Some(_) => return self.fail(node, "mode must be WxH or WxH@Hz"),
            None => (spec, None),
        };
        let Some((w, h)) = dimensions.split_once('x') else {
            return self.fail(node, "mode must be WxH or WxH@Hz");
        };
        if h.contains('x') {
            return self.fail(node, "mode must be WxH or WxH@Hz");
        }
        let width = w
            .parse::<i32>()
            .ok()
            .filter(|v| *v > 0)
            .ok_or_else(|| self.error(node, "mode width must be a positive 32-bit integer"))?;
        let height = h
            .parse::<i32>()
            .ok()
            .filter(|v| *v > 0)
            .ok_or_else(|| self.error(node, "mode height must be a positive 32-bit integer"))?;
        Ok(OutputModePreference {
            width,
            height,
            refresh_millihertz: refresh,
        })
    }

    fn output_position(&self, node: &KdlNode) -> Result<Point<i32, Logical>, Error> {
        self.shape(node, 0, &["x", "y"], false)?;
        let axis = |name| {
            node.get(name)
                .and_then(KdlValue::as_integer)
                .and_then(|value| i32::try_from(value).ok())
                .ok_or_else(|| self.error(node, format!("expected 32-bit property {name}")))
        };
        Ok((axis("x")?, axis("y")?).into())
    }

    fn output_transform(&self, node: &KdlNode) -> Result<Transform, Error> {
        match self.string(node)? {
            "normal" => Ok(Transform::Normal),
            "90" => Ok(Transform::_90),
            "180" => Ok(Transform::_180),
            "270" => Ok(Transform::_270),
            "flipped" => Ok(Transform::Flipped),
            "flipped-90" => Ok(Transform::Flipped90),
            "flipped-180" => Ok(Transform::Flipped180),
            "flipped-270" => Ok(Transform::Flipped270),
            _ => self.fail(
                node,
                "transform must be normal, 90, 180, 270, flipped, flipped-90, flipped-180, or flipped-270",
            ),
        }
    }

    fn layout_kind(&self, node: &KdlNode) -> Result<LayoutKind, Error> {
        match self.string(node)? {
            "floating" => Ok(LayoutKind::Floating),
            "master-stack" => Ok(LayoutKind::MasterStack),
            "scrolling" => Ok(LayoutKind::Scrolling),
            _ => self.fail(node, "layout must be floating, scrolling or master-stack"),
        }
    }

    fn padding(&self, node: &KdlNode, padding: &mut Padding) -> Result<(), Error> {
        self.shape(node, 0, &[], true)?;
        let children = self.children(node)?;
        self.unique(children)?;
        for node in children.nodes() {
            let target = match node.name().value() {
                "top" => &mut padding.top,
                "right" => &mut padding.right,
                "bottom" => &mut padding.bottom,
                "left" => &mut padding.left,
                _ => return self.fail(node, "unknown padding edge"),
            };
            *target = self.nonnegative(node)?;
        }
        Ok(())
    }

    fn gestures(&self, node: &KdlNode, target: &mut TouchpadGestureConfig) -> Result<(), Error> {
        self.shape(node, 0, &[], true)?;
        let children = self.children(node)?;
        self.unique(children)?;
        for node in children.nodes() {
            match node.name().value() {
                "enabled" => target.enabled = self.boolean(node)?,
                "fingers" => {
                    target.swipe_fingers = self.int_range(
                        node,
                        3,
                        4,
                        "gestures fingers must be an integer from 3 to 4",
                    )? as u32;
                }
                "threshold" => {
                    target.swipe_threshold = self.int_range(
                        node,
                        40,
                        400,
                        "gestures threshold must be an integer from 40 to 400",
                    )? as u32;
                }
                "natural" => target.natural = self.boolean(node)?,
                _ => return self.fail(node, "unknown gesture setting"),
            }
        }
        Ok(())
    }

    fn animations(&self, node: &KdlNode, current: Animations) -> Result<Animations, Error> {
        self.shape(node, 0, &[], true)?;
        let children = self.children(node)?;
        self.unique(children)?;
        let mut enabled = current.enabled();
        let mut speed = current.speed();
        let mut dock = current.dock();
        for node in children.nodes() {
            match node.name().value() {
                "enabled" => enabled = self.boolean(node)?,
                "speed" => {
                    self.shape(node, 1, &[], false)?;
                    speed = node
                        .get(0)
                        .and_then(|value| {
                            value
                                .as_float()
                                .or_else(|| value.as_integer().map(|value| value as f64))
                        })
                        .ok_or_else(|| self.error(node, "expected a numeric animation speed"))?;
                    if Animations::new(enabled, speed).is_none() {
                        return self.fail(
                            node,
                            "animation speed must be finite and between 0.1 and 10.0",
                        );
                    }
                }
                "dock" => {
                    dock = match self.string(node)? {
                        "genie" => DockAnimation::Genie,
                        "scale" => DockAnimation::Scale,
                        "card" => DockAnimation::Card,
                        "suck" => DockAnimation::Suck,
                        "fold" => DockAnimation::Fold,
                        "vortex" => DockAnimation::Vortex,
                        _ => {
                            return self.fail(
                                node,
                                "dock animation must be genie, scale, card, suck, fold or vortex",
                            );
                        }
                    };
                }
                _ => return self.fail(node, "unknown animation setting"),
            }
        }
        Ok(Animations::new(enabled, speed).unwrap().with_dock(dock))
    }

    fn appearance(
        &self,
        node: &KdlNode,
        appearance: &mut Appearance,
        portal_appearance: &mut PortalAppearance,
        shadow: &mut ShadowStyle,
        titlebar: &mut TitlebarStyle,
    ) -> Result<(), Error> {
        self.shape(node, 0, &[], true)?;
        let children = self.children(node)?;
        self.unique(children)?;
        for node in children.nodes() {
            match node.name().value() {
                "corner-radius" => appearance.corner_radius = self.nonnegative(node)? as u32,
                "color-scheme" => {
                    portal_appearance.color_scheme = Some(match self.string(node)? {
                        "default" => ColorScheme::Default,
                        "dark" => ColorScheme::Dark,
                        "light" => ColorScheme::Light,
                        _ => {
                            return self.fail(
                                node,
                                "color-scheme must be \"default\", \"dark\", or \"light\"",
                            );
                        }
                    });
                }
                "accent-color" => {
                    portal_appearance.accent_color = Some(self.rgb_color(node)?);
                }
                "contrast" => {
                    portal_appearance.high_contrast = match self.string(node)? {
                        "normal" => false,
                        "high" => true,
                        _ => {
                            return self.fail(node, "contrast must be \"normal\" or \"high\"");
                        }
                    };
                }
                "inactive-dim" => {
                    self.shape(node, 1, &[], false)?;
                    let dim = node
                        .get(0)
                        .and_then(|v| {
                            v.as_float().or_else(|| v.as_integer().map(|n| n as f64))
                        })
                        .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
                        .ok_or_else(|| {
                            self.error(node, "inactive-dim must be a number between 0.0 and 1.0")
                        })?;
                    appearance.inactive_dim = dim as f32;
                }
                "focus-ring" => {
                    self.shape(node, 0, &[], true)?;
                    let children = self.children(node)?;
                    self.unique(children)?;
                    for node in children.nodes() {
                        match node.name().value() {
                            "width" => appearance.focus_width = self.nonnegative(node)? as u32,
                            "color" => appearance.focus_color = self.color(node)?,
                            "inactive-color" => appearance.inactive_focus_color = self.color(node)?,
                            _ => return self.fail(node, "unknown focus-ring setting"),
                        }
                    }
                }
                "shadow" => self.shadow(node, shadow)?,
                "titlebar" => self.titlebar(node, titlebar)?,
                _ => return self.fail(node, "unknown appearance setting"),
            }
        }
        Ok(())
    }

    fn rgb_color(&self, node: &KdlNode) -> Result<[f64; 3], Error> {
        let value = self.string(node)?;
        let Some(hex) = value
            .strip_prefix('#')
            .filter(|hex| hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        else {
            return self.fail(node, "accent-color must be #RRGGBB");
        };
        let mut color = [0.0; 3];
        for (index, channel) in color.iter_mut().enumerate() {
            *channel =
                f64::from(u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).unwrap()) / 255.0;
        }
        Ok(color)
    }

    fn int_range(&self, node: &KdlNode, min: i32, max: i32, message: &str) -> Result<i32, Error> {
        self.shape(node, 1, &[], false)?;
        node.get(0)
            .and_then(KdlValue::as_integer)
            .and_then(|value| i32::try_from(value).ok())
            .filter(|value| (min..=max).contains(value))
            .ok_or_else(|| self.error(node, message))
    }

    fn shadow(&self, node: &KdlNode, shadow: &mut ShadowStyle) -> Result<(), Error> {
        self.shape(node, 0, &[], true)?;
        let children = self.children(node)?;
        self.unique(children)?;
        for node in children.nodes() {
            match node.name().value() {
                "enabled" => shadow.enabled = self.boolean(node)?,
                "radius" => {
                    shadow.radius = self.int_range(
                        node,
                        0,
                        96,
                        "shadow radius must be an integer from 0 to 96",
                    )? as u32;
                }
                "unfocused-radius" => {
                    shadow.unfocused_radius = self.int_range(
                        node,
                        0,
                        96,
                        "shadow unfocused-radius must be an integer from 0 to 96",
                    )? as u32;
                }
                "spread" => {
                    shadow.spread = self.int_range(
                        node,
                        -32,
                        32,
                        "shadow spread must be an integer from -32 to 32",
                    )?;
                }
                "offset-x" => {
                    shadow.offset_x = self.int_range(
                        node,
                        -64,
                        64,
                        "shadow offset-x must be an integer from -64 to 64",
                    )?;
                }
                "offset-y" => {
                    shadow.offset_y = self.int_range(
                        node,
                        -64,
                        64,
                        "shadow offset-y must be an integer from -64 to 64",
                    )?;
                }
                "color" => shadow.color = self.color(node)?,
                "unfocused-color" => shadow.unfocused_color = self.color(node)?,
                "floating-only" => shadow.floating_only = self.boolean(node)?,
                _ => return self.fail(node, "unknown shadow setting"),
            }
        }
        Ok(())
    }

    fn titlebar(&self, node: &KdlNode, titlebar: &mut TitlebarStyle) -> Result<(), Error> {
        self.shape(node, 0, &[], true)?;
        let children = self.children(node)?;
        self.unique(children)?;
        let mut color_updates: Vec<(&str, [f32; 4])> = Vec::new();
        for node in children.nodes() {
            match node.name().value() {
                "enabled" => titlebar.enabled = self.boolean(node)?,
                "height" => {
                    self.shape(node, 1, &[], false)?;
                    titlebar.height = node
                        .get(0)
                        .and_then(KdlValue::as_integer)
                        .and_then(|value| i32::try_from(value).ok())
                        .filter(|value| (20..=64).contains(value))
                        .ok_or_else(|| {
                            self.error(node, "titlebar height must be an integer from 20 to 64")
                        })?;
                }
                "theme" => {
                    let theme = match self.string(node)? {
                        "dark" => TitlebarTheme::Dark,
                        "light" => TitlebarTheme::Light,
                        _ => return self.fail(node, "titlebar theme must be dark or light"),
                    };
                    titlebar.theme = theme;
                    titlebar.colors = TitlebarColors::for_theme(theme);
                }
                "buttons-side" => {
                    titlebar.buttons_side = match self.string(node)? {
                        "left" => TitlebarButtonSide::Left,
                        "right" => TitlebarButtonSide::Right,
                        _ => {
                            return self.fail(node, "titlebar buttons-side must be left or right");
                        }
                    };
                }
                "buttons" => {
                    self.shape(node, node.entries().len(), &[], false)?;
                    if node.entries().len() > 3 {
                        return self.fail(node, "titlebar supports at most 3 buttons");
                    }
                    let mut buttons = Vec::with_capacity(node.entries().len());
                    for entry in node.entries() {
                        let Some(name) = entry.value().as_string() else {
                            return self.fail(node, "titlebar button names must be strings");
                        };
                        let kind = match name {
                            "minimize" => TitlebarButtonKind::Minimize,
                            "maximize" => TitlebarButtonKind::Maximize,
                            "close" => TitlebarButtonKind::Close,
                            _ => {
                                return self.fail(
                                    node,
                                    "titlebar button must be minimize, maximize or close",
                                );
                            }
                        };
                        if buttons.contains(&kind) {
                            return self.fail(node, "duplicate titlebar button");
                        }
                        buttons.push(kind);
                    }
                    titlebar.buttons = buttons;
                }
                "button-style" => {
                    titlebar.button_style = match self.string(node)? {
                        "symbols" => TitlebarButtonStyle::Symbols,
                        "traffic-lights" => TitlebarButtonStyle::TrafficLights,
                        "minimal" => TitlebarButtonStyle::Minimal,
                        _ => {
                            return self.fail(
                                node,
                                "titlebar button-style must be symbols, traffic-lights or minimal",
                            );
                        }
                    };
                }
                "title-align" => {
                    titlebar.title_align = match self.string(node)? {
                        "center" => TitlebarAlign::Center,
                        "left" => TitlebarAlign::Left,
                        "right" => TitlebarAlign::Right,
                        _ => {
                            return self.fail(
                                node,
                                "titlebar title-align must be center, left or right",
                            );
                        }
                    };
                }
                "show-icon" => titlebar.show_icon = self.boolean(node)?,
                name @ ("background"
                | "unfocused-background"
                | "title-color"
                | "unfocused-title-color"
                | "divider-color"
                | "button-color"
                | "unfocused-button-color"
                | "button-hover-background"
                | "button-press-background"
                | "close-hover-background"
                | "close-press-background"
                | "close-hover-color") => {
                    color_updates.push((name, self.straight_color(node)?));
                }
                "icons" => self.titlebar_icons(node, &mut titlebar.icons)?,
                _ => return self.fail(node, "unknown titlebar setting"),
            }
        }
        for (name, color) in color_updates {
            let target = match name {
                "background" => &mut titlebar.colors.background,
                "unfocused-background" => &mut titlebar.colors.unfocused_background,
                "title-color" => &mut titlebar.colors.title,
                "unfocused-title-color" => &mut titlebar.colors.unfocused_title,
                "divider-color" => &mut titlebar.colors.divider,
                "button-color" => &mut titlebar.colors.button,
                "unfocused-button-color" => &mut titlebar.colors.unfocused_button,
                "button-hover-background" => &mut titlebar.colors.button_hover_bg,
                "button-press-background" => &mut titlebar.colors.button_press_bg,
                "close-hover-background" => &mut titlebar.colors.close_hover_bg,
                "close-press-background" => &mut titlebar.colors.close_press_bg,
                "close-hover-color" => &mut titlebar.colors.close_hover_fg,
                _ => unreachable!("matched color keys above"),
            };
            *target = color;
        }
        Ok(())
    }

    fn titlebar_icons(
        &self,
        node: &KdlNode,
        icons: &mut afar_core::wayland::TitlebarButtonIcons,
    ) -> Result<(), Error> {
        self.shape(node, 0, &[], true)?;
        let children = self.children(node)?;
        self.unique(children)?;
        for child in children.nodes() {
            let source = if let Some(glyph) = child.get("glyph") {
                self.shape(child, 0, &["glyph"], false)?;
                let value = glyph
                    .as_string()
                    .filter(|value| !value.is_empty() && !value.contains('\0'))
                    .ok_or_else(|| self.error(child, "icon glyph must be a non-empty string"))?;
                TitlebarIconSource::Glyph(value.to_owned())
            } else {
                let value = self.string(child)?;
                if value == "default" {
                    TitlebarIconSource::Default
                } else if !value.is_empty() && !value.contains('\0') {
                    TitlebarIconSource::IconNameOrPath(value.to_owned())
                } else {
                    return self.fail(
                        child,
                        "icon must be \"default\" or a non-empty icon name or file path",
                    );
                }
            };
            match child.name().value() {
                "minimize" => icons.minimize = source,
                "maximize" => icons.maximize = source,
                "restore" => icons.restore = source,
                "close" => icons.close = source,
                _ => return self.fail(child, "unknown titlebar icon button"),
            }
        }
        Ok(())
    }

    fn color(&self, node: &KdlNode) -> Result<[f32; 4], Error> {
        self.parse_color(node, true)
    }

    fn straight_color(&self, node: &KdlNode) -> Result<[f32; 4], Error> {
        self.parse_color(node, false)
    }

    fn parse_color(&self, node: &KdlNode, premultiply: bool) -> Result<[f32; 4], Error> {
        let value = self.string(node)?;
        let Some(hex) = value.strip_prefix('#').filter(|hex| {
            matches!(hex.len(), 6 | 8) && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) else {
            return self.fail(node, "color must be #RRGGBB or #RRGGBBAA");
        };
        let mut color = [1.; 4];
        for (index, value) in color.iter_mut().take(hex.len() / 2).enumerate() {
            *value =
                f32::from(u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).unwrap()) / 255.;
        }
        if premultiply {
            for index in 0..3 {
                color[index] *= color[3];
            }
        }
        Ok(color)
    }

    fn column_ratio(&self, node: &KdlNode) -> Result<f64, Error> {
        self.shape(node, 1, &[], false)?;
        node.get(0)
            .and_then(KdlValue::as_float)
            .filter(|value| value.is_finite() && *value > 0. && *value <= 1.)
            .ok_or_else(|| {
                self.error(
                    node,
                    "column-width must be a finite fraction greater than zero and at most 1.0",
                )
            })
    }

    fn width_presets(&self, node: &KdlNode) -> Result<Vec<f64>, Error> {
        self.shape(node, node.entries().len(), &[], false)?;
        if node.entries().is_empty() {
            return self.fail(node, "width-presets requires at least one fraction");
        }
        let mut presets = Vec::with_capacity(node.entries().len());
        for entry in node.entries() {
            let Some(value) = entry
                .value()
                .as_float()
                .filter(|value| value.is_finite() && *value > 0. && *value <= 1.)
            else {
                return self.fail(
                    node,
                    "width-presets must contain finite fractions greater than zero and at most 1.0",
                );
            };
            if presets.last().is_some_and(|previous| *previous >= value) {
                return self.fail(node, "width-presets must be strictly increasing");
            }
            presets.push(value);
        }
        Ok(presets)
    }

    fn ratio(&self, node: &KdlNode) -> Result<f64, Error> {
        self.shape(node, 1, &[], false)?;
        node.get(0)
            .and_then(KdlValue::as_float)
            .filter(|value| (0.1..=0.9).contains(value))
            .ok_or_else(|| self.error(node, "expected a finite master ratio from 0.1 to 0.9"))
    }
    fn property_bool(&self, node: &KdlNode, name: &str) -> Result<bool, Error> {
        node.get(name)
            .and_then(KdlValue::as_bool)
            .ok_or_else(|| self.error(node, format!("expected boolean property {name}")))
    }
    fn spawn(&self, node: &KdlNode) -> Result<std::sync::Arc<[String]>, Error> {
        self.shape(node, node.entries().len(), &[], false)?;
        let argv: Vec<_> = node
            .entries()
            .iter()
            .map(|entry| {
                entry
                    .value()
                    .as_string()
                    .map(String::from)
                    .ok_or_else(|| self.error(node, "spawn arguments must be strings"))
            })
            .collect::<Result<_, _>>()?;
        afar_control::validate_spawn(&argv).map_err(|message| self.error(node, message))?;
        Ok(argv.into())
    }

    fn action(&self, node: &KdlNode) -> Result<Action, Error> {
        let window = |operation| Ok(Action::Window(operation));
        match node.name().value() {
            "app.spawn" => Ok(Action::Spawn(self.spawn(node)?)),
            "window.close"
            | "window.minimize"
            | "window.center"
            | "window.snap_picker"
            | "window.toggle_fullscreen"
            | "window.toggle_maximized"
            | "window.toggle_floating"
            | "window.toggle_always_on_top"
            | "window.toggle_sticky"
            | "window.begin_move"
            | "window.begin_resize"
            | "layout.center_column"
            | "layout.cycle_width"
            | "layout.toggle_full_width"
            | "layout.toggle_tabbed"
            | "pointer.release"
            | "overview.toggle"
            | "screenshot"
            | "screenshot.screen"
            | "screenshot.window"
            | "space.next"
            | "space.previous"
            | "shortcuts.toggle_inhibition"
            | "session.quit" => {
                self.shape(node, 0, &[], false)?;
                match node.name().value() {
                    "window.close" => window(Shortcut::Close),
                    "window.minimize" => window(Shortcut::Minimize),
                    "window.center" => window(Shortcut::Center),
                    "window.snap_picker" => window(Shortcut::SnapPicker),
                    "layout.center_column" => window(Shortcut::CenterColumn),
                    "layout.cycle_width" => window(Shortcut::CycleWidth),
                    "layout.toggle_full_width" => window(Shortcut::ToggleFullWidth),
                    "layout.toggle_tabbed" => window(Shortcut::Tabbed(None)),
                    "window.toggle_floating" => window(Shortcut::ToggleFloating),
                    "window.toggle_always_on_top" => window(Shortcut::SetAlwaysOnTop(None)),
                    "window.toggle_sticky" => window(Shortcut::SetSticky(None)),
                    "window.toggle_fullscreen" => {
                        window(Shortcut::Mode(WindowModeAction::ToggleFullscreen))
                    }
                    "window.toggle_maximized" => {
                        window(Shortcut::Mode(WindowModeAction::ToggleMaximize))
                    }
                    "window.begin_move" => {
                        window(Shortcut::KeyboardOperation(KeyboardWindowOperation::Move))
                    }
                    "window.begin_resize" => {
                        window(Shortcut::KeyboardOperation(KeyboardWindowOperation::Resize))
                    }
                    "pointer.release" => window(Shortcut::ReleasePointer),
                    "overview.toggle" => Ok(Action::ToggleOverview),
                    "screenshot" => Ok(Action::ScreenshotRegion),
                    "screenshot.screen" => Ok(Action::ScreenshotScreen),
                    "screenshot.window" => Ok(Action::ScreenshotWindow),
                    "space.next" => Ok(Action::StepSpace { previous: false }),
                    "space.previous" => Ok(Action::StepSpace { previous: true }),
                    "session.quit" => Ok(Action::Quit),
                    _ => Ok(Action::ToggleInhibition),
                }
            }
            "space.switch" | "window.move_to_space" => {
                let slot = self.int_range(
                    node,
                    1,
                    9,
                    "workspace slot must be an integer from 1 to 9",
                )? as u32;
                if node.name().value() == "space.switch" {
                    Ok(Action::SwitchSpace(slot))
                } else {
                    window(Shortcut::MoveToSpace(slot))
                }
            }
            "layout.set_tabbed" => {
                self.shape(node, 0, &["enabled"], false)?;
                window(Shortcut::Tabbed(Some(self.property_bool(node, "enabled")?)))
            }
            "window.set_floating" => {
                self.shape(node, 0, &["floating"], false)?;
                window(Shortcut::SetFloating(self.property_bool(node, "floating")?))
            }
            "window.set_always_on_top" | "window.set_sticky" => {
                self.shape(node, 1, &[], false)?;
                let enabled = node
                    .get(0)
                    .and_then(KdlValue::as_bool)
                    .ok_or_else(|| self.error(node, "expected a boolean argument"))?;
                if node.name().value() == "window.set_always_on_top" {
                    window(Shortcut::SetAlwaysOnTop(Some(enabled)))
                } else {
                    window(Shortcut::SetSticky(Some(enabled)))
                }
            }
            "scratchpad.toggle" | "window.toggle_scratchpad" => {
                let positional = node
                    .entries()
                    .iter()
                    .filter(|entry| entry.name().is_none())
                    .count();
                let name = match positional {
                    0 => {
                        self.shape(node, 0, &[], false)?;
                        std::sync::Arc::from("default")
                    }
                    1 => {
                        let name = self.string(node)?;
                        if name.is_empty() {
                            return self.fail(node, "scratchpad name must be nonempty");
                        }
                        std::sync::Arc::from(name)
                    }
                    _ => return self.fail(node, "expected at most one scratchpad name"),
                };
                Ok(if node.name().value() == "scratchpad.toggle" {
                    Action::ToggleScratchpad(name)
                } else {
                    Action::WindowToggleScratchpad(name)
                })
            }
            "shortcut.trigger" => {
                self.shape(node, 0, &["app-id", "id"], false)?;
                let app_id = node
                    .get("app-id")
                    .and_then(KdlValue::as_string)
                    .filter(|text| !text.is_empty() && !text.contains('\0'))
                    .ok_or_else(|| {
                        self.error(node, "shortcut.trigger requires nonempty app-id without NUL")
                    })?;
                let id = node
                    .get("id")
                    .and_then(KdlValue::as_string)
                    .filter(|text| !text.is_empty() && !text.contains('\0'))
                    .ok_or_else(|| {
                        self.error(node, "shortcut.trigger requires nonempty id without NUL")
                    })?;
                Ok(Action::TriggerGlobalShortcut {
                    app_id: std::sync::Arc::from(app_id),
                    id: std::sync::Arc::from(id),
                })
            }
            "window.set_mode" => {
                self.shape(node, 0, &["mode"], false)?;
                window(Shortcut::Mode(
                    match node.get("mode").and_then(KdlValue::as_string) {
                        Some("normal") => WindowModeAction::Restore,
                        Some("maximized") => WindowModeAction::SetMaximized(true),
                        Some("fullscreen") => WindowModeAction::SetFullscreen(true),
                        _ => {
                            return self
                                .fail(node, "mode must be normal, maximized, or fullscreen");
                        }
                    },
                ))
            }
            "layout.join" | "layout.split" => {
                self.shape(node, 0, &["direction"], false)?;
                let direction = match node.get("direction").and_then(KdlValue::as_string) {
                    Some("left") => afar_control::HorizontalDirection::Left,
                    Some("right") => afar_control::HorizontalDirection::Right,
                    _ => return self.fail(node, "direction must be left or right"),
                };
                window(if node.name().value() == "layout.join" {
                    Shortcut::Join(direction)
                } else {
                    Shortcut::Split(direction)
                })
            }
            "focus.direction" | "layout.move" => {
                self.shape(node, 0, &["direction"], false)?;
                let direction = match node.get("direction").and_then(KdlValue::as_string) {
                    Some("left") => Direction::Left,
                    Some("down") => Direction::Down,
                    Some("up") => Direction::Up,
                    Some("right") => Direction::Right,
                    _ => return self.fail(node, "direction must be left, down, up, or right"),
                };
                window(if node.name().value() == "layout.move" {
                    Shortcut::Reorder(direction)
                } else {
                    Shortcut::Focus(direction)
                })
            }
            "focus.output" | "window.move_to_output" => {
                self.shape(node, 0, &["direction", "name"], false)?;
                let target = match (node.get("direction"), node.get("name")) {
                    (Some(dir), None) => {
                        let direction = match dir.as_string() {
                            Some("left") => Direction::Left,
                            Some("down") => Direction::Down,
                            Some("up") => Direction::Up,
                            Some("right") => Direction::Right,
                            _ => {
                                return self.fail(
                                    node,
                                    "direction must be left, down, up, or right",
                                );
                            }
                        };
                        OutputTarget::Direction(direction)
                    }
                    (None, Some(name)) => {
                        let Some(name) = name
                            .as_string()
                            .filter(|name| !name.is_empty() && !name.contains('\0'))
                        else {
                            return self.fail(node, "name must be a nonempty output name without NUL");
                        };
                        OutputTarget::Name(std::sync::Arc::from(name))
                    }
                    _ => {
                        return self.fail(
                            node,
                            "expected exactly one of direction or name",
                        );
                    }
                };
                Ok(if node.name().value() == "focus.output" {
                    Action::FocusOutput(target)
                } else {
                    Action::WindowMoveToOutput(target)
                })
            }
            "focus.cycle" | "focus.switch" => {
                self.shape(node, 0, &["previous"], false)?;
                let previous = match node.get("previous") {
                    None => false,
                    Some(_) => self.property_bool(node, "previous")?,
                };
                Ok(if node.name().value() == "focus.cycle" {
                    Action::Cycle { previous }
                } else {
                    Action::Switch { previous }
                })
            }
            "window.move" | "window.resize" => {
                self.shape(node, 0, &["dx", "dy"], false)?;
                let number = |name| {
                    node.get(name)
                        .and_then(KdlValue::as_integer)
                        .and_then(|n| i32::try_from(n).ok())
                        .ok_or_else(|| self.error(node, format!("expected 32-bit property {name}")))
                };
                let delta = (number("dx")?, number("dy")?).into();
                window(if node.name().value() == "window.move" {
                    Shortcut::Move(delta)
                } else {
                    Shortcut::Resize(delta)
                })
            }
            _ => self.fail(node, "unknown or unimplemented command"),
        }
    }
}

#[derive(Clone)]
pub(crate) struct FileSelection {
    pub path: PathBuf,
    pub watch: bool,
    explicit: bool,
}
impl FileSelection {
    pub fn resolve(explicit: Option<PathBuf>) -> io::Result<Self> {
        let is_explicit = explicit.is_some();
        let path = if let Some(path) = explicit {
            path
        } else {
            let root = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"))
                })
                .ok_or_else(|| {
                    io::Error::other("XDG_CONFIG_HOME or HOME is required to locate config.kdl")
                })?;
            root.join("afar/config.kdl")
        };
        let path = if path.is_absolute() {
            path
        } else {
            std::env::current_dir()?.join(path)
        };
        Ok(Self {
            path,
            watch: true,
            explicit: is_explicit,
        })
    }
    pub fn check(&self) -> Result<(), Error> {
        self.load_required().map(|_| ())
    }
    pub fn load_required(&self) -> Result<Settings, Error> {
        self.load_file(true)
            .0
            .map(|settings| settings.expect("successful required load has settings"))
    }
    pub(super) fn load_required_with_watched(&self) -> (Result<Settings, Error>, Vec<PathBuf>) {
        let (result, watched) = self.load_file(true);
        (
            result.map(|settings| settings.expect("successful required load has settings")),
            watched,
        )
    }
    pub fn load(&self) -> Result<Option<Settings>, Error> {
        self.load_file(self.explicit).0
    }
    pub(super) fn load_with_watched(&self) -> (Result<Option<Settings>, Error>, Vec<PathBuf>) {
        self.load_file(self.explicit)
    }
    pub(super) fn read_source(&self) -> io::Result<String> {
        read_regular_file(&self.path)
    }
    fn load_file(&self, required: bool) -> (Result<Option<Settings>, Error>, Vec<PathBuf>) {
        match self.read_source() {
            Ok(source) => {
                let (result, watched) = Settings::parse_with_watched(&self.path, &source);
                (result.map(Some), watched)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound && !required => (Ok(None), Vec::new()),
            Err(err) => (Err(error(&self.path, "", 0, err.to_string())), Vec::new()),
        }
    }
}

struct IncludeContext {
    stack: Vec<(PathBuf, Option<PathBuf>)>,
    watched: Vec<PathBuf>,
    included_count: usize,
    startup: Vec<std::sync::Arc<[String]>>,
    outputs: BTreeMap<String, ConfiguredOutput>,
}

impl IncludeContext {
    fn new(root: &Path) -> Self {
        let cleaned = clean_path(root);
        let canonical = std::fs::canonicalize(&cleaned).ok();
        Self {
            stack: vec![(cleaned, canonical)],
            watched: Vec::new(),
            included_count: 0,
            startup: Vec::new(),
            outputs: BTreeMap::new(),
        }
    }

    fn record_watch(&mut self, path: &Path) {
        if !self.watched.iter().any(|existing| existing == path) {
            self.watched.push(path.to_path_buf());
        }
    }

    fn is_active(&self, path: &Path) -> bool {
        let canonical = std::fs::canonicalize(path).ok();
        self.stack.iter().any(|(lex, canon)| {
            lex == path || (canonical.is_some() && canon.as_ref() == canonical.as_ref())
        })
    }

    fn push(&mut self, path: &Path) {
        let canonical = std::fs::canonicalize(path).ok();
        self.stack.push((path.to_path_buf(), canonical));
    }

    fn pop(&mut self) {
        self.stack.pop();
    }
}

fn resolve_include_path(base_file: &Path, raw: &str) -> PathBuf {
    let candidate = Path::new(raw);
    if candidate.is_absolute() {
        clean_path(candidate)
    } else {
        let parent = base_file.parent().unwrap_or_else(|| Path::new("."));
        clean_path(&parent.join(candidate))
    }
}

fn clean_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) => {}
                _ => out.push(component.as_os_str()),
            },
            Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {
                out.push(component.as_os_str());
            }
        }
    }
    out
}

fn read_regular_file(path: &Path) -> io::Result<String> {
    use rustix::fs::{Mode, OFlags, open};

    // A FIFO replacement must not block before its file type can be checked.
    let file = File::from(open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("configuration must be a regular file"));
    }
    let mut contents = String::new();
    file.take(MAX_FILE_SIZE + 1).read_to_string(&mut contents)?;
    if contents.len() as u64 > MAX_FILE_SIZE {
        return Err(io::Error::other("configuration exceeds 1 MiB"));
    }
    Ok(contents)
}
