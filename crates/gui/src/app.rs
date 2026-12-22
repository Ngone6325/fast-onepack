//! Calm `magpie`-inspired `gpui-kit` desktop interface for `fast-onepack`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::{ScrollableElement as _, Scrollbar, ScrollbarMode};
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IndexPath, InteractiveElementExt as _, Sizable as _,
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{Lang, Strings};
use crate::icons::CustomIcon;
use crate::model::{
    BuildForm, DPI_AWARE_MODES, DepsMode, DoctorReport, DpiAware, ENTRY_KINDS, EntryKind,
    InspectReport, LogLevel, LogLine, PYTHON_VERSIONS, PackMode, Preset, SUPPORTED_TARGETS,
    build_cli_args, classify_log_line, detect_entry_tag, expected_output_path, format_bytes,
    format_cli_command, format_elapsed, from_toml_str, host_target, sniff_entry_framework,
    to_toml_string,
};
use crate::runner::{
    BuildEvent, BuildHandle, detect_cli_version, launch_output, locate_cli, run_doctor, run_init,
    run_inspect, spawn_build,
};
use crate::storage::{
    BuildHistoryEntry, GuiSettings, format_relative_time, load_history, now_unix_secs,
    path_size_bytes, push_history, save_history, save_settings,
};
use crate::theme::{Palette, apply_theme};

const MAX_LOG_LINES: usize = 2000;
const MAX_INSPECT_ROWS: usize = 250;
const TITLEBAR_HEIGHT: Pixels = px(42.);
const SIDEBAR_WIDTH: Pixels = px(212.);
const SIDEBAR_COLLAPSED_WIDTH: Pixels = px(56.);
const PRESET_COUNT: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NavView {
    #[default]
    Build,
    Config,
    Inspect,
    Doctor,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum OptionsTab {
    #[default]
    General,
    Windows,
    Linux,
    MacOs,
}

impl OptionsTab {
    fn to_index(self) -> usize {
        match self {
            OptionsTab::General => 0,
            OptionsTab::Windows => 1,
            OptionsTab::Linux => 2,
            OptionsTab::MacOs => 3,
        }
    }

    fn from_index(ix: usize) -> Self {
        match ix {
            1 => OptionsTab::Windows,
            2 => OptionsTab::Linux,
            3 => OptionsTab::MacOs,
            _ => OptionsTab::General,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum BuildStatus {
    #[default]
    Idle,
    Running,
    Success,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowseField {
    EntryFile,
    OutDir,
    VenvDir,
    RequirementsFile,
    IconFile,
    SplashFile,
    SignPfxFile,
    SigntoolFile,
    AppimagetoolFile,
    EntitlementsFile,
    InspectPath,
    SettingsOutDir,
}

struct FormInputs {
    // Core
    entry_file: Entity<InputState>,
    name: Entity<InputState>,
    entry_kind: Entity<SelectState<SearchableVec<SharedString>>>,
    entry: Entity<InputState>,
    target: Entity<SelectState<SearchableVec<SharedString>>>,
    python: Entity<SelectState<SearchableVec<SharedString>>>,
    out_dir: Entity<InputState>,

    // Deps
    venv: Entity<InputState>,
    requirements: Entity<InputState>,
    dependencies: Entity<InputState>,
    index_url: Entity<InputState>,
    manylinux: Entity<InputState>,

    // General
    hidden_imports: Entity<InputState>,
    include_packages: Entity<InputState>,
    exclude_modules: Entity<InputState>,
    add_data: Entity<InputState>,
    extra_bins: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    workers: Entity<InputState>,

    // Windows
    icon: Entity<InputState>,
    splash: Entity<InputState>,
    dpi_aware: Entity<SelectState<SearchableVec<SharedString>>>,
    file_version: Entity<InputState>,
    product_version: Entity<InputState>,
    product_name: Entity<InputState>,
    company_name: Entity<InputState>,
    file_description: Entity<InputState>,
    legal_copyright: Entity<InputState>,
    sign_pfx: Entity<InputState>,
    sign_thumbprint: Entity<InputState>,
    sign_timestamp: Entity<InputState>,
    sign_password_env: Entity<InputState>,
    signtool: Entity<InputState>,

    // Linux
    desktop_categories: Entity<InputState>,
    desktop_comment: Entity<InputState>,
    deb_maintainer: Entity<InputState>,
    deb_depends: Entity<InputState>,
    appimagetool: Entity<InputState>,

    // macOS
    bundle_id: Entity<InputState>,
    codesign: Entity<InputState>,
    entitlements: Entity<InputState>,
    notarize_profile: Entity<InputState>,
}

pub struct OnepackApp {
    settings: GuiSettings,
    nav: NavView,
    active_preset: Preset,
    show_advanced: bool,
    options_tab: OptionsTab,
    form: BuildForm,
    inputs: FormInputs,
    preset_select: Entity<SelectState<SearchableVec<SharedString>>>,
    settings_out_dir_input: Entity<InputState>,

    // Cached entry-file framework detection
    sniffed_entry_path: String,
    sniffed_entry_tag: Option<&'static str>,

    // CLI discovery
    cli_path: Option<PathBuf>,
    cli_version: Option<String>,

    // Build state & live logs
    build_status: BuildStatus,
    build_handle: Option<BuildHandle>,
    build_started_at: Option<Instant>,
    build_elapsed: Option<Duration>,
    last_output: Option<PathBuf>,
    last_error: Option<String>,
    logs: Vec<LogLine>,
    show_logs: bool,
    history: Vec<BuildHistoryEntry>,

    // Feedback flash indicator
    flash_copied_tag: Option<(&'static str, Instant)>,

    // Inspect view
    inspect_path_input: Entity<InputState>,
    inspect_filter_input: Entity<InputState>,
    inspect_report: Option<InspectReport>,
    inspect_loading: bool,
    inspect_error: Option<String>,

    // Doctor view
    doctor_target_select: Entity<SelectState<SearchableVec<SharedString>>>,
    doctor_report: Option<DoctorReport>,
    doctor_loading: bool,
    doctor_error: Option<String>,
    doctor_loaded_once: bool,

    // Explicit scroll handles for guaranteed wheel + scrollbar scrolling on every view
    scroll_sidebar: ScrollHandle,
    scroll_build: ScrollHandle,
    scroll_logs: ScrollHandle,
    scroll_config: ScrollHandle,
    scroll_inspect: ScrollHandle,
    scroll_doctor: ScrollHandle,
    scroll_settings: ScrollHandle,

    // Active subscriptions
    _subscriptions: Vec<Subscription>,
}

fn preset_labels(s: &'static Strings) -> Vec<SharedString> {
    vec![
        s.preset_fastapi.into(),
        s.preset_gui.into(),
        s.preset_cli.into(),
        s.preset_cross_linux.into(),
    ]
}

fn preset_to_index(p: Preset) -> usize {
    match p {
        Preset::FastApi => 0,
        Preset::GuiApp => 1,
        Preset::CliScript => 2,
        Preset::CrossLinux => 3,
    }
}

fn preset_from_index(ix: usize) -> Preset {
    match ix {
        1 => Preset::GuiApp,
        2 => Preset::CliScript,
        3 => Preset::CrossLinux,
        _ => Preset::FastApi,
    }
}

fn preset_from_label(label: &str, s: &'static Strings) -> Option<Preset> {
    if label == s.preset_fastapi {
        Some(Preset::FastApi)
    } else if label == s.preset_gui {
        Some(Preset::GuiApp)
    } else if label == s.preset_cli {
        Some(Preset::CliScript)
    } else if label == s.preset_cross_linux {
        Some(Preset::CrossLinux)
    } else {
        None
    }
}

fn make_input(
    placeholder: &'static str,
    default_value: &str,
    window: &mut Window,
    cx: &mut Context<OnepackApp>,
) -> Entity<InputState> {
    let val = default_value.to_string();
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(val)
    })
}

fn make_select(
    items: &[&str],
    selected: &str,
    window: &mut Window,
    cx: &mut Context<OnepackApp>,
) -> Entity<SelectState<SearchableVec<SharedString>>> {
    let vec_items: Vec<SharedString> = items.iter().map(|s| SharedString::from(*s)).collect();
    let idx = items
        .iter()
        .position(|s| *s == selected)
        .map(IndexPath::new);
    cx.new(|cx| SelectState::new(SearchableVec::new(vec_items), idx, window, cx))
}

fn make_preset_select(
    s: &'static Strings,
    active: Preset,
    window: &mut Window,
    cx: &mut Context<OnepackApp>,
) -> Entity<SelectState<SearchableVec<SharedString>>> {
    let items = preset_labels(s);
    let idx = Some(IndexPath::new(
        preset_to_index(active).min(PRESET_COUNT - 1),
    ));
    cx.new(|cx| SelectState::new(SearchableVec::new(items), idx, window, cx))
}

/// Bulletproof vertical scroll container with explicit `ScrollHandle` and visible thin scrollbar.
fn scroll_pane(
    id: &'static str,
    handle: &ScrollHandle,
    content: impl IntoElement,
) -> impl IntoElement {
    let scroll_area = div()
        .id(id)
        .size_full()
        .flex()
        .flex_col()
        .overflow_y_scroll()
        .track_scroll(handle)
        .child(div().w_full().flex_none().child(content));

    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
        .child(scroll_area)
        .child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(handle)
                    .id((ElementId::from(id), "vbar"))
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout(),
            ),
        )
}

impl OnepackApp {
    pub fn new(
        settings: GuiSettings,
        initial_view: NavView,
        initial_advanced: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let s = settings.lang.t();
        let mut form = BuildForm::default();
        if !settings.default_out_dir.trim().is_empty() {
            form.out_dir = settings.default_out_dir.clone();
        }
        let custom_cli = settings.cli_path.as_deref().map(Path::new);
        let cli_path = locate_cli(custom_cli);
        let cli_version = cli_path.as_deref().and_then(detect_cli_version);
        let history = load_history();

        let inputs = FormInputs {
            entry_file: make_input(s.ph_entry_file, &form.entry_file, window, cx),
            name: make_input(s.ph_name, &form.name, window, cx),
            entry_kind: make_select(ENTRY_KINDS, form.entry_kind.as_str(), window, cx),
            entry: make_input(s.ph_entry, &form.entry, window, cx),
            target: make_select(SUPPORTED_TARGETS, &form.target, window, cx),
            python: make_select(PYTHON_VERSIONS, &form.python, window, cx),
            out_dir: make_input(s.ph_out_dir, &form.out_dir, window, cx),

            venv: make_input(s.ph_venv, &form.venv, window, cx),
            requirements: make_input(s.ph_requirements, &form.requirements, window, cx),
            dependencies: make_input(s.ph_dependencies, &form.dependencies, window, cx),
            index_url: make_input(s.ph_index_url, &form.index_url, window, cx),
            manylinux: make_input(s.ph_manylinux, &form.manylinux, window, cx),

            hidden_imports: make_input(s.ph_hidden_imports, &form.hidden_imports, window, cx),
            include_packages: make_input(s.ph_include_packages, &form.include_packages, window, cx),
            exclude_modules: make_input(s.ph_exclude_modules, &form.exclude_modules, window, cx),
            add_data: make_input(s.ph_add_data, &form.add_data, window, cx),
            extra_bins: make_input(s.ph_extra_bins, &form.extra_bins, window, cx),
            host: make_input("127.0.0.1", &form.host, window, cx),
            port: make_input("8000", &form.port, window, cx),
            workers: make_input("1", &form.workers, window, cx),

            icon: make_input(s.ph_icon, &form.icon, window, cx),
            splash: make_input(s.ph_splash, &form.splash, window, cx),
            dpi_aware: make_select(DPI_AWARE_MODES, form.dpi_aware.as_str(), window, cx),
            file_version: make_input("1.0.0.0", &form.file_version, window, cx),
            product_version: make_input("1.0.0", &form.product_version, window, cx),
            product_name: make_input("", &form.product_name, window, cx),
            company_name: make_input("", &form.company_name, window, cx),
            file_description: make_input("", &form.file_description, window, cx),
            legal_copyright: make_input("", &form.legal_copyright, window, cx),
            sign_pfx: make_input(s.ph_sign_pfx, &form.sign_pfx, window, cx),
            sign_thumbprint: make_input(s.ph_sign_thumbprint, &form.sign_thumbprint, window, cx),
            sign_timestamp: make_input(s.ph_sign_timestamp, &form.sign_timestamp, window, cx),
            sign_password_env: make_input(
                "FAST_ONEPACK_PFX_PASSWORD",
                &form.sign_password_env,
                window,
                cx,
            ),
            signtool: make_input("", &form.signtool, window, cx),

            desktop_categories: make_input("Utility;", &form.desktop_categories, window, cx),
            desktop_comment: make_input("", &form.desktop_comment, window, cx),
            deb_maintainer: make_input("App <dev@example.com>", &form.deb_maintainer, window, cx),
            deb_depends: make_input("", &form.deb_depends, window, cx),
            appimagetool: make_input("", &form.appimagetool, window, cx),

            bundle_id: make_input("com.example.app", &form.bundle_id, window, cx),
            codesign: make_input("-", &form.codesign, window, cx),
            entitlements: make_input("", &form.entitlements, window, cx),
            notarize_profile: make_input("", &form.notarize_profile, window, cx),
        };

        let active_preset = Preset::FastApi;
        let preset_select = make_preset_select(s, active_preset, window, cx);
        let settings_out_dir_input =
            make_input(s.ph_out_dir, &settings.default_out_dir, window, cx);
        let inspect_path_input = make_input(s.inspect_ph_path, "", window, cx);
        let inspect_filter_input = make_input(s.inspect_filter_ph, "", window, cx);
        let doctor_target_select = make_select(SUPPORTED_TARGETS, host_target(), window, cx);

        let mut subs = Vec::new();
        let text_inputs: Vec<&Entity<InputState>> = vec![
            &inputs.entry_file,
            &inputs.name,
            &inputs.entry,
            &inputs.out_dir,
            &inputs.venv,
            &inputs.requirements,
            &inputs.dependencies,
            &inputs.index_url,
            &inputs.manylinux,
            &inputs.hidden_imports,
            &inputs.include_packages,
            &inputs.exclude_modules,
            &inputs.add_data,
            &inputs.extra_bins,
            &inputs.host,
            &inputs.port,
            &inputs.workers,
            &inputs.icon,
            &inputs.splash,
            &inputs.file_version,
            &inputs.product_version,
            &inputs.product_name,
            &inputs.company_name,
            &inputs.file_description,
            &inputs.legal_copyright,
            &inputs.sign_pfx,
            &inputs.sign_thumbprint,
            &inputs.sign_timestamp,
            &inputs.sign_password_env,
            &inputs.signtool,
            &inputs.desktop_categories,
            &inputs.desktop_comment,
            &inputs.deb_maintainer,
            &inputs.deb_depends,
            &inputs.appimagetool,
            &inputs.bundle_id,
            &inputs.codesign,
            &inputs.entitlements,
            &inputs.notarize_profile,
        ];
        for ent in text_inputs {
            subs.push(cx.subscribe(ent, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.sync_form_from_inputs(cx);
                    this.refresh_entry_sniff();
                    cx.notify();
                }
            }));
        }
        subs.push(cx.subscribe(
            &settings_out_dir_input,
            |this, ent, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = ent.read(cx).value().trim().to_string();
                    this.settings.default_out_dir = if val.is_empty() {
                        "dist".to_string()
                    } else {
                        val
                    };
                    save_settings(&this.settings);
                    cx.notify();
                }
            },
        ));
        subs.push(
            cx.subscribe(&inspect_filter_input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );

        subs.push(cx.subscribe_in(
            &preset_select,
            window,
            |this, _, event: &SelectEvent<SearchableVec<SharedString>>, window, cx| {
                if let SelectEvent::Confirm(Some(val)) = event {
                    let s = this.settings.lang.t();
                    let preset =
                        preset_from_label(val.as_ref(), s).unwrap_or_else(|| preset_from_index(0));
                    this.apply_preset(preset, window, cx);
                }
            },
        ));
        subs.push(cx.subscribe(
            &inputs.entry_kind,
            |this, _, event: &SelectEvent<SearchableVec<SharedString>>, cx| {
                if let SelectEvent::Confirm(Some(val)) = event {
                    this.form.entry_kind = EntryKind::from_label(val.as_ref());
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe(
            &inputs.target,
            |this, _, event: &SelectEvent<SearchableVec<SharedString>>, cx| {
                if let SelectEvent::Confirm(Some(val)) = event {
                    this.form.target = val.to_string();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe(
            &inputs.python,
            |this, _, event: &SelectEvent<SearchableVec<SharedString>>, cx| {
                if let SelectEvent::Confirm(Some(val)) = event {
                    this.form.python = val.to_string();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe(
            &inputs.dpi_aware,
            |this, _, event: &SelectEvent<SearchableVec<SharedString>>, cx| {
                if let SelectEvent::Confirm(Some(val)) = event {
                    this.form.dpi_aware = DpiAware::from_label(val.as_ref());
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe(
            &doctor_target_select,
            |this, _, event: &SelectEvent<SearchableVec<SharedString>>, cx| {
                if let SelectEvent::Confirm(Some(_)) = event {
                    this.run_doctor_async(cx);
                }
            },
        ));

        let mut app = Self {
            settings,
            nav: initial_view,
            active_preset,
            show_advanced: initial_advanced,
            options_tab: OptionsTab::General,
            form,
            inputs,
            preset_select,
            settings_out_dir_input,
            sniffed_entry_path: String::new(),
            sniffed_entry_tag: None,
            cli_path,
            cli_version,
            build_status: BuildStatus::Idle,
            build_handle: None,
            build_started_at: None,
            build_elapsed: None,
            last_output: None,
            last_error: None,
            logs: Vec::new(),
            show_logs: false,
            history,
            flash_copied_tag: None,
            inspect_path_input,
            inspect_filter_input,
            inspect_report: None,
            inspect_loading: false,
            inspect_error: None,
            doctor_target_select,
            doctor_report: None,
            doctor_loading: false,
            doctor_error: None,
            doctor_loaded_once: false,
            scroll_sidebar: ScrollHandle::new(),
            scroll_build: ScrollHandle::new(),
            scroll_logs: ScrollHandle::new(),
            scroll_config: ScrollHandle::new(),
            scroll_inspect: ScrollHandle::new(),
            scroll_doctor: ScrollHandle::new(),
            scroll_settings: ScrollHandle::new(),
            _subscriptions: subs,
        };
        if initial_view == NavView::Doctor {
            app.run_doctor_async(cx);
        }
        app
    }

    fn palette(&self) -> Palette {
        Palette::for_mode(self.settings.is_dark)
    }

    fn strings(&self) -> &'static Strings {
        self.settings.lang.t()
    }

    fn refresh_entry_sniff(&mut self) {
        let path = self.form.entry_file.trim();
        if path == self.sniffed_entry_path {
            return;
        }
        self.sniffed_entry_path = path.to_string();
        self.sniffed_entry_tag = sniff_entry_framework(path);
    }

    fn sync_form_from_inputs(&mut self, cx: &App) {
        let f = &mut self.form;
        let inp = &self.inputs;
        let val = |e: &Entity<InputState>| e.read(cx).value().to_string();

        f.entry_file = val(&inp.entry_file);
        f.name = val(&inp.name);
        f.entry = val(&inp.entry);
        f.out_dir = val(&inp.out_dir);
        f.venv = val(&inp.venv);
        f.requirements = val(&inp.requirements);
        f.dependencies = val(&inp.dependencies);
        f.index_url = val(&inp.index_url);
        f.manylinux = val(&inp.manylinux);
        f.hidden_imports = val(&inp.hidden_imports);
        f.include_packages = val(&inp.include_packages);
        f.exclude_modules = val(&inp.exclude_modules);
        f.add_data = val(&inp.add_data);
        f.extra_bins = val(&inp.extra_bins);
        f.host = val(&inp.host);
        f.port = val(&inp.port);
        f.workers = val(&inp.workers);
        f.icon = val(&inp.icon);
        f.splash = val(&inp.splash);
        f.file_version = val(&inp.file_version);
        f.product_version = val(&inp.product_version);
        f.product_name = val(&inp.product_name);
        f.company_name = val(&inp.company_name);
        f.file_description = val(&inp.file_description);
        f.legal_copyright = val(&inp.legal_copyright);
        f.sign_pfx = val(&inp.sign_pfx);
        f.sign_thumbprint = val(&inp.sign_thumbprint);
        f.sign_timestamp = val(&inp.sign_timestamp);
        f.sign_password_env = val(&inp.sign_password_env);
        f.signtool = val(&inp.signtool);
        f.desktop_categories = val(&inp.desktop_categories);
        f.desktop_comment = val(&inp.desktop_comment);
        f.deb_maintainer = val(&inp.deb_maintainer);
        f.deb_depends = val(&inp.deb_depends);
        f.appimagetool = val(&inp.appimagetool);
        f.bundle_id = val(&inp.bundle_id);
        f.codesign = val(&inp.codesign);
        f.entitlements = val(&inp.entitlements);
        f.notarize_profile = val(&inp.notarize_profile);

        if let Some(v) = inp.entry_kind.read(cx).selected_value() {
            f.entry_kind = EntryKind::from_label(v.as_ref());
        }
        if let Some(v) = inp.target.read(cx).selected_value() {
            f.target = v.to_string();
        }
        if let Some(v) = inp.python.read(cx).selected_value() {
            f.python = v.to_string();
        }
        if let Some(v) = inp.dpi_aware.read(cx).selected_value() {
            f.dpi_aware = DpiAware::from_label(v.as_ref());
        }
    }

    fn apply_form_to_inputs(&self, window: &mut Window, cx: &mut Context<Self>) {
        let f = &self.form;
        let inp = &self.inputs;
        let set_i = |e: &Entity<InputState>, v: &str, w: &mut Window, cx: &mut Context<Self>| {
            e.update(cx, |state, cx| state.set_value(v.to_string(), w, cx));
        };
        let set_s = |e: &Entity<SelectState<SearchableVec<SharedString>>>,
                     v: &str,
                     w: &mut Window,
                     cx: &mut Context<Self>| {
            let key = SharedString::from(v.to_string());
            e.update(cx, |state, cx| state.set_selected_value(&key, w, cx));
        };

        set_i(&inp.entry_file, &f.entry_file, window, cx);
        set_i(&inp.name, &f.name, window, cx);
        set_s(&inp.entry_kind, f.entry_kind.as_str(), window, cx);
        set_i(&inp.entry, &f.entry, window, cx);
        set_s(&inp.target, &f.target, window, cx);
        set_s(&inp.python, &f.python, window, cx);
        set_i(&inp.out_dir, &f.out_dir, window, cx);

        set_i(&inp.venv, &f.venv, window, cx);
        set_i(&inp.requirements, &f.requirements, window, cx);
        set_i(&inp.dependencies, &f.dependencies, window, cx);
        set_i(&inp.index_url, &f.index_url, window, cx);
        set_i(&inp.manylinux, &f.manylinux, window, cx);

        set_i(&inp.hidden_imports, &f.hidden_imports, window, cx);
        set_i(&inp.include_packages, &f.include_packages, window, cx);
        set_i(&inp.exclude_modules, &f.exclude_modules, window, cx);
        set_i(&inp.add_data, &f.add_data, window, cx);
        set_i(&inp.extra_bins, &f.extra_bins, window, cx);
        set_i(&inp.host, &f.host, window, cx);
        set_i(&inp.port, &f.port, window, cx);
        set_i(&inp.workers, &f.workers, window, cx);

        set_i(&inp.icon, &f.icon, window, cx);
        set_i(&inp.splash, &f.splash, window, cx);
        set_s(&inp.dpi_aware, f.dpi_aware.as_str(), window, cx);
        set_i(&inp.file_version, &f.file_version, window, cx);
        set_i(&inp.product_version, &f.product_version, window, cx);
        set_i(&inp.product_name, &f.product_name, window, cx);
        set_i(&inp.company_name, &f.company_name, window, cx);
        set_i(&inp.file_description, &f.file_description, window, cx);
        set_i(&inp.legal_copyright, &f.legal_copyright, window, cx);
        set_i(&inp.sign_pfx, &f.sign_pfx, window, cx);
        set_i(&inp.sign_thumbprint, &f.sign_thumbprint, window, cx);
        set_i(&inp.sign_timestamp, &f.sign_timestamp, window, cx);
        set_i(&inp.sign_password_env, &f.sign_password_env, window, cx);
        set_i(&inp.signtool, &f.signtool, window, cx);

        set_i(&inp.desktop_categories, &f.desktop_categories, window, cx);
        set_i(&inp.desktop_comment, &f.desktop_comment, window, cx);
        set_i(&inp.deb_maintainer, &f.deb_maintainer, window, cx);
        set_i(&inp.deb_depends, &f.deb_depends, window, cx);
        set_i(&inp.appimagetool, &f.appimagetool, window, cx);

        set_i(&inp.bundle_id, &f.bundle_id, window, cx);
        set_i(&inp.codesign, &f.codesign, window, cx);
        set_i(&inp.entitlements, &f.entitlements, window, cx);
        set_i(&inp.notarize_profile, &f.notarize_profile, window, cx);
    }

    fn set_flash(&mut self, tag: &'static str, cx: &mut Context<Self>) {
        self.flash_copied_tag = Some((tag, Instant::now()));
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            let _ = this.update(cx, |view, cx| {
                if let Some((_, at)) = view.flash_copied_tag
                    && at.elapsed() >= Duration::from_millis(1500)
                {
                    view.flash_copied_tag = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn is_flashed(&self, tag: &'static str) -> bool {
        self.flash_copied_tag
            .is_some_and(|(t, at)| t == tag && at.elapsed() < Duration::from_millis(1600))
    }

    fn set_lang(&mut self, lang: Lang, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.lang == lang {
            return;
        }
        self.settings.lang = lang;
        save_settings(&self.settings);
        let s = lang.t();
        let items = preset_labels(s);
        let active_ix = IndexPath::new(preset_to_index(self.active_preset));
        self.preset_select.update(cx, |state, cx| {
            state.set_items(SearchableVec::new(items), window, cx);
            state.set_selected_index(Some(active_ix), window, cx);
        });
        cx.notify();
    }

    fn toggle_lang(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_lang(self.settings.lang.toggle(), window, cx);
    }

    fn set_theme(&mut self, is_dark: bool, cx: &mut Context<Self>) {
        if self.settings.is_dark == is_dark {
            return;
        }
        self.settings.is_dark = is_dark;
        save_settings(&self.settings);
        apply_theme(is_dark, cx);
        cx.notify();
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.set_theme(!self.settings.is_dark, cx);
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.settings.sidebar_collapsed = !self.settings.sidebar_collapsed;
        save_settings(&self.settings);
        cx.notify();
    }

    fn refresh_current(&mut self, cx: &mut Context<Self>) {
        let custom = self.settings.cli_path.as_deref().map(Path::new);
        self.cli_path = locate_cli(custom);
        self.cli_version = self.cli_path.as_deref().and_then(detect_cli_version);
        match self.nav {
            NavView::Doctor => self.run_doctor_async(cx),
            NavView::Inspect => self.run_inspect_from_input(cx),
            _ => cx.notify(),
        }
    }

    fn switch_nav(&mut self, nav: NavView, cx: &mut Context<Self>) {
        self.sync_form_from_inputs(cx);
        self.nav = nav;
        if nav == NavView::Doctor && !self.doctor_loaded_once && !self.doctor_loading {
            self.run_doctor_async(cx);
        }
        cx.notify();
    }

    fn apply_preset(&mut self, preset: Preset, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_form_from_inputs(cx);
        self.active_preset = preset;
        self.form.apply_preset(preset);
        self.apply_form_to_inputs(window, cx);
        self.refresh_entry_sniff();
        cx.notify();
    }

    fn copy_cli(&mut self, cx: &mut Context<Self>) {
        self.sync_form_from_inputs(cx);
        let cmd = format_cli_command(&self.form);
        cx.write_to_clipboard(ClipboardItem::new_string(cmd));
        self.set_flash("cli", cx);
        cx.notify();
    }

    fn copy_toml(&mut self, cx: &mut Context<Self>) {
        self.sync_form_from_inputs(cx);
        let text = to_toml_string(&self.form);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.set_flash("toml", cx);
        cx.notify();
    }

    fn copy_logs(&mut self, cx: &mut Context<Self>) {
        let joined = self
            .logs
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(joined));
        self.set_flash("log", cx);
        cx.notify();
    }

    fn push_log(&mut self, text: String, level: LogLevel) {
        if self.logs.len() >= MAX_LOG_LINES {
            let drain = self.logs.len() + 1 - MAX_LOG_LINES;
            self.logs.drain(0..drain);
        }
        self.logs.push(LogLine { text, level });
    }

    fn locate_cli_dialog(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select fast-onepack executable".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let ver = detect_cli_version(&path);
            let path_str = path.display().to_string();
            let _ = this.update(cx, |view, cx| {
                view.settings.cli_path = Some(path_str);
                save_settings(&view.settings);
                view.cli_path = Some(path);
                view.cli_version = ver;
                view.last_error = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn reset_cli_auto(&mut self, cx: &mut Context<Self>) {
        self.settings.cli_path = None;
        save_settings(&self.settings);
        self.cli_path = locate_cli(None);
        self.cli_version = self.cli_path.as_deref().and_then(detect_cli_version);
        cx.notify();
    }

    fn clear_history(&mut self, cx: &mut Context<Self>) {
        self.history.clear();
        save_history(&self.history);
        cx.notify();
    }

    fn browse_field_in(&mut self, field: BrowseField, window: &mut Window, cx: &mut Context<Self>) {
        let is_dir = matches!(
            field,
            BrowseField::OutDir | BrowseField::VenvDir | BrowseField::SettingsOutDir
        );
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: !is_dir,
            directories: is_dir,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let text = path.display().to_string();
            let _ = this.update_in(cx, |view, window, cx| {
                let target_input = match field {
                    BrowseField::EntryFile => {
                        view.form.entry_file = text.clone();
                        view.refresh_entry_sniff();
                        view.inputs.entry_file.clone()
                    }
                    BrowseField::OutDir => {
                        view.form.out_dir = text.clone();
                        view.inputs.out_dir.clone()
                    }
                    BrowseField::VenvDir => {
                        view.form.venv = text.clone();
                        view.inputs.venv.clone()
                    }
                    BrowseField::RequirementsFile => {
                        view.form.requirements = text.clone();
                        view.inputs.requirements.clone()
                    }
                    BrowseField::IconFile => {
                        view.form.icon = text.clone();
                        view.inputs.icon.clone()
                    }
                    BrowseField::SplashFile => {
                        view.form.splash = text.clone();
                        view.inputs.splash.clone()
                    }
                    BrowseField::SignPfxFile => {
                        view.form.sign_pfx = text.clone();
                        view.inputs.sign_pfx.clone()
                    }
                    BrowseField::SigntoolFile => {
                        view.form.signtool = text.clone();
                        view.inputs.signtool.clone()
                    }
                    BrowseField::AppimagetoolFile => {
                        view.form.appimagetool = text.clone();
                        view.inputs.appimagetool.clone()
                    }
                    BrowseField::EntitlementsFile => {
                        view.form.entitlements = text.clone();
                        view.inputs.entitlements.clone()
                    }
                    BrowseField::InspectPath => view.inspect_path_input.clone(),
                    BrowseField::SettingsOutDir => {
                        view.settings.default_out_dir = text.clone();
                        save_settings(&view.settings);
                        view.settings_out_dir_input.clone()
                    }
                };
                target_input.update(cx, |state, cx| state.set_value(text, window, cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn load_toml_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select fast-onepack.toml or pyproject.toml".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let is_pyproject = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("pyproject.toml"));
            let result = fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|content| {
                    from_toml_str(&content, is_pyproject).map_err(|e| e.to_string())
                });
            let _ = this.update_in(cx, |view, window, cx| match result {
                Ok(loaded) => {
                    view.form = loaded;
                    view.apply_form_to_inputs(window, cx);
                    view.refresh_entry_sniff();
                    view.last_error = None;
                    view.push_log(
                        format!("Loaded config: {}", path.display()),
                        LogLevel::Success,
                    );
                    cx.notify();
                }
                Err(err) => {
                    view.last_error = Some(err.clone());
                    view.show_logs = true;
                    view.push_log(
                        format!("Error: failed to load TOML: {err}"),
                        LogLevel::Error,
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn save_toml_dialog(&mut self, cx: &mut Context<Self>) {
        self.sync_form_from_inputs(cx);
        let content = to_toml_string(&self.form);
        let default_dir = Path::new(self.form.entry_file.trim())
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
            .map(Path::to_path_buf)
            .or_else(dirs::document_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let rx = cx.prompt_for_new_path(&default_dir, Some("fast-onepack.toml"));
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(Ok(Some(dest))) = rx.await else {
                return;
            };
            let res = fs::write(&dest, content);
            let _ = this.update(cx, |view, cx| match res {
                Ok(()) => {
                    view.last_error = None;
                    view.push_log(
                        format!("Saved config: {}", dest.display()),
                        LogLevel::Success,
                    );
                    cx.notify();
                }
                Err(err) => {
                    view.last_error = Some(err.to_string());
                    view.show_logs = true;
                    view.push_log(
                        format!("Error: failed to save TOML: {err}"),
                        LogLevel::Error,
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn init_toml_action(&mut self, cx: &mut Context<Self>) {
        let Some(cli) = self.cli_path.clone() else {
            self.last_error = Some(self.strings().err_no_cli.to_string());
            cx.notify();
            return;
        };
        let default_dir = Path::new(self.form.entry_file.trim())
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
            .map(Path::to_path_buf)
            .or_else(dirs::document_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let rx = cx.prompt_for_new_path(&default_dir, Some("fast-onepack.toml"));
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(Ok(Some(dest))) = rx.await else {
                return;
            };
            let res = cx
                .background_executor()
                .spawn(async move { run_init(&cli, &dest, true) })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(msg) => {
                    view.show_logs = true;
                    for line in msg.lines() {
                        view.push_log(line.to_string(), LogLevel::Success);
                    }
                    cx.notify();
                }
                Err(err) => {
                    view.last_error = Some(err.to_string());
                    view.show_logs = true;
                    view.push_log(format!("Error: {err}"), LogLevel::Error);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn start_build(&mut self, cx: &mut Context<Self>) {
        if self.build_status == BuildStatus::Running {
            return;
        }
        self.sync_form_from_inputs(cx);
        let s = self.strings();

        let Some(cli) = self.cli_path.clone() else {
            self.last_error = Some(s.err_no_cli.to_string());
            self.build_status = BuildStatus::Failed;
            self.show_logs = true;
            self.push_log(format!("Error: {}", s.err_no_cli), LogLevel::Error);
            cx.notify();
            return;
        };
        if self.form.entry_file.trim().is_empty() {
            self.last_error = Some(s.err_no_entry_file.to_string());
            self.build_status = BuildStatus::Failed;
            self.show_logs = true;
            self.push_log(format!("Error: {}", s.err_no_entry_file), LogLevel::Error);
            cx.notify();
            return;
        }

        let args = build_cli_args(&self.form);
        let predicted = expected_output_path(&self.form);
        let cwd = std::env::current_dir().ok();
        let meta_app_name = self.form.effective_app_name();
        let meta_entry_file = self.form.entry_file.trim().to_string();
        let meta_mode = self.form.mode.as_str().to_string();
        let meta_target = self.form.target.clone();
        let meta_python = self.form.python.clone();
        let meta_verified = self.form.verify;

        self.logs.clear();
        self.show_logs = true;
        self.last_error = None;
        self.last_output = None;
        self.build_elapsed = None;
        self.build_started_at = Some(Instant::now());
        self.build_status = BuildStatus::Running;
        self.push_log(
            format!("$ {}", format_cli_command(&self.form)),
            LogLevel::Normal,
        );

        let (tx, rx) = mpsc::channel::<BuildEvent>();
        match spawn_build(&cli, &args, cwd.as_deref(), tx) {
            Ok(handle) => {
                self.build_handle = Some(handle);
                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    loop {
                        let mut batch = Vec::new();
                        let mut finished = None;
                        let mut disconnected = false;
                        loop {
                            match rx.try_recv() {
                                Ok(BuildEvent::Log { is_stderr, line }) => {
                                    batch.push((is_stderr, line));
                                }
                                Ok(ev @ BuildEvent::Finished { .. }) => {
                                    finished = Some(ev);
                                    break;
                                }
                                Err(mpsc::TryRecvError::Empty) => break,
                                Err(mpsc::TryRecvError::Disconnected) => {
                                    disconnected = true;
                                    break;
                                }
                            }
                        }

                        let still_alive = this
                            .update(cx, |view, cx| {
                                for (is_stderr, line) in batch {
                                    let lvl = classify_log_line(&line, is_stderr);
                                    view.push_log(line, lvl);
                                }
                                if let Some(started) = view.build_started_at {
                                    view.build_elapsed = Some(started.elapsed());
                                }
                                if let Some(BuildEvent::Finished {
                                    success,
                                    exit_code,
                                    cancelled,
                                    error,
                                }) = finished
                                {
                                    view.build_handle = None;
                                    let elapsed_secs =
                                        view.build_elapsed.map(|d| d.as_secs_f64()).unwrap_or(0.0);
                                    if cancelled {
                                        view.build_status = BuildStatus::Cancelled;
                                        view.push_log(
                                            "Build cancelled by user.".to_string(),
                                            LogLevel::Warn,
                                        );
                                    } else if success {
                                        view.build_status = BuildStatus::Success;
                                        view.last_output = Some(predicted.clone());
                                        let size_bytes = path_size_bytes(&predicted);
                                        let verified = meta_verified
                                            || view.logs.iter().any(|l| {
                                                l.text.starts_with("[fast-onepack-verify] ok:")
                                            });
                                        push_history(
                                            &mut view.history,
                                            BuildHistoryEntry {
                                                app_name: meta_app_name.clone(),
                                                entry_file: meta_entry_file.clone(),
                                                mode: meta_mode.clone(),
                                                target: meta_target.clone(),
                                                python: meta_python.clone(),
                                                output_path: predicted.display().to_string(),
                                                size_bytes,
                                                elapsed_secs,
                                                success: true,
                                                verified,
                                                timestamp_secs: now_unix_secs(),
                                            },
                                        );
                                        save_history(&view.history);
                                        view.push_log(
                                            format!("Build finished -> {}", predicted.display()),
                                            LogLevel::Success,
                                        );
                                    } else {
                                        view.build_status = BuildStatus::Failed;
                                        let msg = error.unwrap_or_else(|| match exit_code {
                                            Some(code) => format!("exit code {code}"),
                                            None => "process terminated".to_string(),
                                        });
                                        push_history(
                                            &mut view.history,
                                            BuildHistoryEntry {
                                                app_name: meta_app_name.clone(),
                                                entry_file: meta_entry_file.clone(),
                                                mode: meta_mode.clone(),
                                                target: meta_target.clone(),
                                                python: meta_python.clone(),
                                                output_path: predicted.display().to_string(),
                                                size_bytes: None,
                                                elapsed_secs,
                                                success: false,
                                                verified: false,
                                                timestamp_secs: now_unix_secs(),
                                            },
                                        );
                                        save_history(&view.history);
                                        view.last_error = Some(msg.clone());
                                        view.push_log(
                                            format!("Error: build failed ({msg})"),
                                            LogLevel::Error,
                                        );
                                    }
                                    cx.notify();
                                    return false;
                                }
                                if disconnected {
                                    view.build_handle = None;
                                    if view.build_status == BuildStatus::Running {
                                        view.build_status = BuildStatus::Failed;
                                    }
                                    cx.notify();
                                    return false;
                                }
                                cx.notify();
                                true
                            })
                            .unwrap_or(false);

                        if !still_alive {
                            break;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(50))
                            .await;
                    }
                })
                .detach();
            }
            Err(err) => {
                self.build_status = BuildStatus::Failed;
                self.last_error = Some(err.to_string());
                self.push_log(format!("Error: {err}"), LogLevel::Error);
            }
        }
        cx.notify();
    }

    fn cancel_build(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.build_handle.take() {
            handle.cancel();
        }
        cx.notify();
    }

    fn open_path(&self, path: &Path, cx: &mut Context<Self>) {
        cx.reveal_path(path);
    }

    fn inspect_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let text = path.display().to_string();
        self.inspect_path_input
            .update(cx, |state, cx| state.set_value(text, window, cx));
        self.nav = NavView::Inspect;
        self.run_inspect_async(path, cx);
        cx.notify();
    }

    fn run_app_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        if let Err(err) = launch_output(path) {
            self.last_error = Some(err.to_string());
            self.show_logs = true;
            self.push_log(format!("Error: {err}"), LogLevel::Error);
            cx.notify();
        }
    }

    fn run_inspect_from_input(&mut self, cx: &mut Context<Self>) {
        let raw = self.inspect_path_input.read(cx).value().to_string();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        self.run_inspect_async(PathBuf::from(trimmed), cx);
    }

    fn run_inspect_async(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(cli) = self.cli_path.clone() else {
            self.inspect_error = Some(self.strings().err_no_cli.to_string());
            cx.notify();
            return;
        };
        self.inspect_loading = true;
        self.inspect_error = None;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { run_inspect(&cli, &path) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.inspect_loading = false;
                match res {
                    Ok(report) => {
                        view.inspect_report = Some(report);
                        view.inspect_error = None;
                    }
                    Err(err) => {
                        view.inspect_report = None;
                        view.inspect_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_doctor_async(&mut self, cx: &mut Context<Self>) {
        let Some(cli) = self.cli_path.clone() else {
            self.doctor_error = Some(self.strings().err_no_cli.to_string());
            self.doctor_loaded_once = true;
            cx.notify();
            return;
        };
        let target = self
            .doctor_target_select
            .read(cx)
            .selected_value()
            .map(|v| v.to_string());
        self.doctor_loading = true;
        self.doctor_error = None;
        self.doctor_loaded_once = true;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { run_doctor(&cli, target.as_deref()) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.doctor_loading = false;
                match res {
                    Ok(report) => {
                        view.doctor_report = Some(report);
                        view.doctor_error = None;
                    }
                    Err(err) => {
                        view.doctor_report = None;
                        view.doctor_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Seamless frameless titlebar + collapsible magpie-style sidebar
    // -----------------------------------------------------------------------

    fn breadcrumb_parts(&self, s: &'static Strings) -> (&'static str, &'static str) {
        match self.nav {
            NavView::Build => (s.group_pack, s.nav_build),
            NavView::Config => (s.group_pack, s.nav_config),
            NavView::Inspect => (s.group_artifact, s.nav_inspect),
            NavView::Doctor => (s.group_system, s.nav_doctor),
            NavView::Settings => (s.group_system, s.nav_settings),
        }
    }

    fn render_window_btn(
        id: &'static str,
        icon: IconName,
        area: WindowControlArea,
        is_close: bool,
        p: Palette,
    ) -> impl IntoElement {
        let is_windows = cfg!(target_os = "windows");
        let is_linux = cfg!(target_os = "linux");
        let hover_bg = if is_close {
            p.win_close_hover
        } else {
            p.surface_hover
        };
        let hover_fg = if is_close {
            Hsla::from(rgb(0xFFFFFF))
        } else {
            p.ink
        };

        div()
            .id(id)
            .w(px(42.))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(p.ink_secondary)
            .hover(|st| st.bg(hover_bg).text_color(hover_fg))
            .when(is_windows, |this| this.window_control_area(area))
            .when(is_linux, |this| {
                this.on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    match area {
                        WindowControlArea::Min => window.minimize_window(),
                        WindowControlArea::Max => window.zoom_window(),
                        WindowControlArea::Close => window.remove_window(),
                        WindowControlArea::Drag => {}
                    }
                })
            })
            .child(Icon::new(icon).with_size(px(12.)))
    }

    fn render_titlebar(
        &self,
        window: &Window,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let collapsed = self.settings.sidebar_collapsed;
        let left_w = if collapsed {
            SIDEBAR_COLLAPSED_WIDTH
        } else {
            SIDEBAR_WIDTH
        };
        let is_macos = cfg!(target_os = "macos");
        let (group, page) = self.breadcrumb_parts(s);
        let max_icon = if window.is_maximized() {
            IconName::WindowRestore
        } else {
            IconName::WindowMaximize
        };

        h_flex()
            .h(TITLEBAR_HEIGHT)
            .w_full()
            .flex_shrink_0()
            .items_center()
            // Left segment seamlessly extends the sidebar surface to the top window edge
            .child(
                h_flex()
                    .w(left_w)
                    .h_full()
                    .flex_shrink_0()
                    .bg(p.sidebar)
                    .border_r_1()
                    .border_color(p.sidebar_border)
                    .items_center()
                    .when(is_macos, |el| el.pl(px(74.)))
                    .when(!is_macos && !collapsed, |el| el.px_3().gap_2())
                    .when(!is_macos && collapsed, |el| el.justify_center())
                    .child(
                        div()
                            .id("tb-collapse-sidebar")
                            .w(px(26.))
                            .h(px(26.))
                            .rounded(px(6.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(p.ink_muted)
                            .hover(|st| st.bg(p.sidebar_hover).text_color(p.ink))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)))
                            .child(
                                Icon::new(if collapsed {
                                    IconName::PanelLeftOpen
                                } else {
                                    IconName::PanelLeft
                                })
                                .with_size(px(15.)),
                            ),
                    )
                    .when(!collapsed, |el| {
                        el.child(
                            h_flex()
                                .id("tb-brand-drag")
                                .flex_1()
                                .h_full()
                                .items_center()
                                .gap_2()
                                .window_control_area(WindowControlArea::Drag)
                                .when(!cfg!(target_os = "windows"), |d| {
                                    d.on_double_click(|_, window, _| window.zoom_window())
                                })
                                .child(
                                    div()
                                        .w(px(20.))
                                        .h(px(20.))
                                        .rounded(px(6.))
                                        .bg(p.brand_bg)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_color(p.brand_fg)
                                        .child(CustomIcon::BrandMark.icon().with_size(px(12.))),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.ink)
                                        .child("fast-onepack"),
                                ),
                        )
                    }),
            )
            // Right segment seamlessly extends the canvas surface to the top window edge
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .bg(p.canvas)
                    .items_center()
                    .pl_5()
                    .child(
                        h_flex()
                            .id("tb-breadcrumb-drag")
                            .h_full()
                            .items_center()
                            .gap_1p5()
                            .flex_1()
                            .min_w_0()
                            .window_control_area(WindowControlArea::Drag)
                            .when(!cfg!(target_os = "windows"), |d| {
                                d.on_double_click(|_, window, _| window.zoom_window())
                            })
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(p.ink_muted)
                                    .child(group),
                            )
                            .child(div().text_size(px(13.)).text_color(p.ink_faint).child("/"))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.ink)
                                    .child(page),
                            ),
                    )
                    // Minimal borderless utility icon buttons (kept outside Drag area)
                    .child(
                        h_flex()
                            .h_full()
                            .items_center()
                            .gap_0p5()
                            .pr(if is_macos { px(12.) } else { px(6.) })
                            .child(
                                div()
                                    .id("tb-refresh")
                                    .w(px(28.))
                                    .h(px(28.))
                                    .rounded(px(6.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .text_color(p.ink_muted)
                                    .hover(|st| st.bg(p.surface_hover).text_color(p.ink))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.refresh_current(cx)),
                                    )
                                    .child(Icon::new(IconName::RotateCw).with_size(px(14.))),
                            )
                            .child(
                                div()
                                    .id("tb-theme")
                                    .w(px(28.))
                                    .h(px(28.))
                                    .rounded(px(6.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .text_color(p.ink_muted)
                                    .hover(|st| st.bg(p.surface_hover).text_color(p.ink))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx)))
                                    .child(
                                        Icon::new(if self.settings.is_dark {
                                            IconName::Sun
                                        } else {
                                            IconName::Moon
                                        })
                                        .with_size(px(14.)),
                                    ),
                            )
                            .child(
                                div()
                                    .id("tb-lang")
                                    .h(px(26.))
                                    .px_2()
                                    .rounded(px(6.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.ink_muted)
                                    .hover(|st| st.bg(p.surface_hover).text_color(p.ink))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_lang(window, cx);
                                    }))
                                    .child(s.lang_toggle),
                            ),
                    )
                    .when(!is_macos, |el| {
                        el.child(
                            h_flex()
                                .h_full()
                                .flex_shrink_0()
                                .items_center()
                                .child(Self::render_window_btn(
                                    "win-min",
                                    IconName::WindowMinimize,
                                    WindowControlArea::Min,
                                    false,
                                    p,
                                ))
                                .child(Self::render_window_btn(
                                    "win-max",
                                    max_icon,
                                    WindowControlArea::Max,
                                    false,
                                    p,
                                ))
                                .child(Self::render_window_btn(
                                    "win-close",
                                    IconName::WindowClose,
                                    WindowControlArea::Close,
                                    true,
                                    p,
                                )),
                        )
                    }),
            )
    }

    fn render_sidebar_item(
        &self,
        target: NavView,
        id: &'static str,
        icon: Icon,
        label: &'static str,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.nav == target;
        let collapsed = self.settings.sidebar_collapsed;
        h_flex()
            .id(id)
            .h(px(34.))
            .w_full()
            .when(collapsed, |el| el.justify_center())
            .when(!collapsed, |el| el.px_2p5().gap_2p5())
            .items_center()
            .rounded(px(8.))
            .cursor_pointer()
            .border_1()
            .border_color(if active {
                p.sidebar_active_border
            } else {
                transparent_black()
            })
            .bg(if active {
                p.sidebar_active_bg
            } else {
                transparent_black()
            })
            .text_color(if active { p.ink } else { p.ink_secondary })
            .when(!active, |el| {
                el.hover(|st| st.bg(p.sidebar_hover).text_color(p.ink))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.switch_nav(target, cx)))
            .child(icon.with_size(px(15.)))
            .when(!collapsed, |el| {
                el.child(
                    div()
                        .text_size(px(13.))
                        .font_weight(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .truncate()
                        .child(label),
                )
            })
    }

    fn render_sidebar_section_label(
        label: &'static str,
        collapsed: bool,
        p: Palette,
    ) -> impl IntoElement {
        if collapsed {
            div().h(px(8.)).into_any_element()
        } else {
            div()
                .px_2p5()
                .pt_3()
                .pb_1()
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.ink_faint)
                .child(label)
                .into_any_element()
        }
    }

    fn render_sidebar_summary_card(&self, s: &'static Strings, p: Palette) -> impl IntoElement {
        let latest = self.history.first();
        let (title, big_val, sub_val, accent_color) = if let Some(item) = latest {
            let size_text = item
                .size_bytes
                .map(format_bytes)
                .unwrap_or_else(|| item.app_name.clone());
            let sub = if item.success {
                let elapsed = format!("{} {:.2}s", s.card_elapsed_prefix, item.elapsed_secs);
                if item.verified {
                    format!("{elapsed} · {}", s.card_verified)
                } else {
                    elapsed
                }
            } else {
                format!("{:.2}s · {}", item.elapsed_secs, s.card_build_failed)
            };
            let color = if item.success { p.emerald } else { p.rose };
            (s.card_latest_build, size_text, sub, color)
        } else {
            (
                s.card_rules_title,
                s.card_rules_value.to_string(),
                s.card_rules_sub.to_string(),
                p.emerald,
            )
        };

        v_flex()
            .w_full()
            .p_3()
            .gap_1()
            .rounded(px(10.))
            .border_1()
            .border_color(p.sidebar_active_border)
            .bg(p.sidebar_active_bg)
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(p.ink_muted)
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.ink)
                    .truncate()
                    .child(big_val),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(accent_color)
                    .truncate()
                    .child(sub_val),
            )
            // Subtle calm horizontal emerald accent line (echoing magpie's bottom-left chart)
            .child(
                div()
                    .mt_1p5()
                    .w_full()
                    .h(px(2.))
                    .rounded_full()
                    .bg(p.hairline)
                    .child(
                        div()
                            .h_full()
                            .w(relative(if latest.is_some() { 0.82 } else { 0.58 }))
                            .rounded_full()
                            .bg(accent_color),
                    ),
            )
    }

    fn render_sidebar(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let collapsed = self.settings.sidebar_collapsed;
        let width = if collapsed {
            SIDEBAR_COLLAPSED_WIDTH
        } else {
            SIDEBAR_WIDTH
        };
        let cli_ok = self.cli_path.is_some();
        let cli_line = match (cli_ok, &self.cli_version) {
            (true, Some(ver)) => format!("CLI {ver}"),
            (true, None) => s.cli_ready.to_string(),
            (false, _) => s.cli_missing.to_string(),
        };

        let nav_list = v_flex()
            .w_full()
            .px_2p5()
            .pb_2()
            .gap_0p5()
            .child(Self::render_sidebar_section_label(
                s.group_pack,
                collapsed,
                p,
            ))
            .child(self.render_sidebar_item(
                NavView::Build,
                "nav-build",
                CustomIcon::Zap.icon(),
                s.nav_build,
                p,
                cx,
            ))
            .child(self.render_sidebar_item(
                NavView::Config,
                "nav-config",
                CustomIcon::FileCode.icon(),
                s.nav_config,
                p,
                cx,
            ))
            .child(Self::render_sidebar_section_label(
                s.group_artifact,
                collapsed,
                p,
            ))
            .child(self.render_sidebar_item(
                NavView::Inspect,
                "nav-inspect",
                Icon::new(IconName::Search),
                s.nav_inspect,
                p,
                cx,
            ))
            .child(Self::render_sidebar_section_label(
                s.group_system,
                collapsed,
                p,
            ))
            .child(self.render_sidebar_item(
                NavView::Doctor,
                "nav-doctor",
                CustomIcon::Activity.icon(),
                s.nav_doctor,
                p,
                cx,
            ));

        v_flex()
            .w(width)
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .bg(p.sidebar)
            .border_r_1()
            .border_color(p.sidebar_border)
            .child(scroll_pane(
                "scroll-sidebar",
                &self.scroll_sidebar,
                nav_list,
            ))
            .child(
                v_flex()
                    .flex_shrink_0()
                    .px_2p5()
                    .pt_2()
                    .pb_3()
                    .gap_2()
                    .when(!collapsed, |el| {
                        el.child(self.render_sidebar_summary_card(s, p))
                    })
                    .child(self.render_sidebar_item(
                        NavView::Settings,
                        "nav-settings",
                        Icon::new(IconName::Settings),
                        s.nav_settings,
                        p,
                        cx,
                    ))
                    .child(
                        h_flex()
                            .id("sidebar-cli-status")
                            .h(px(26.))
                            .when(collapsed, |el| el.justify_center())
                            .when(!collapsed, |el| el.px_2p5().gap_2())
                            .items_center()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|st| st.bg(p.sidebar_hover))
                            .on_click(cx.listener(|this, _, _, cx| this.locate_cli_dialog(cx)))
                            .child(
                                div()
                                    .w(px(7.))
                                    .h(px(7.))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(if cli_ok { p.emerald_bright } else { p.amber }),
                            )
                            .when(!collapsed, |el| {
                                el.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(if cli_ok { p.ink_muted } else { p.amber })
                                        .truncate()
                                        .child(cli_line),
                                )
                            }),
                    ),
            )
    }

    // -----------------------------------------------------------------------
    // Minimal shared controls matching magpie's flat hairline grammar
    // -----------------------------------------------------------------------

    fn render_segmented_pair(
        left: (&'static str, &'static str),
        right: (&'static str, &'static str),
        selected_right: bool,
        p: Palette,
        on_left: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        on_right: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let item = |id: &'static str, label: &'static str, active: bool| {
            div()
                .id(id)
                .h(px(24.))
                .px_2p5()
                .rounded(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(12.))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .border_1()
                .border_color(if active {
                    p.seg_active_border
                } else {
                    transparent_black()
                })
                .bg(if active {
                    p.seg_active_bg
                } else {
                    transparent_black()
                })
                .text_color(if active { p.ink } else { p.ink_muted })
                .child(label)
        };

        h_flex()
            .p(px(2.))
            .gap_0p5()
            .rounded(px(8.))
            .bg(p.seg_track)
            .flex_shrink_0()
            .child(item(left.0, left.1, !selected_right).on_click(cx.listener(
                move |this, _, window, cx| {
                    on_left(this, window, cx);
                },
            )))
            .child(item(right.0, right.1, selected_right).on_click(cx.listener(
                move |this, _, window, cx| {
                    on_right(this, window, cx);
                },
            )))
    }

    fn render_field(
        label: &'static str,
        control: impl IntoElement,
        p: Palette,
    ) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.ink_muted)
                    .child(label),
            )
            .child(control)
    }

    fn render_browse_input(
        &self,
        id: &'static str,
        input: &Entity<InputState>,
        field: BrowseField,
        btn_label: &'static str,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .items_center()
            .child(Input::new(input).small().cleanable(true).flex_1().min_w_0())
            .child(
                Button::new(id)
                    .outline()
                    .small()
                    .label(btn_label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.browse_field_in(field, window, cx);
                    })),
            )
    }

    fn render_hairline_row(content: impl IntoElement, p: Palette) -> impl IntoElement {
        div()
            .w_full()
            .py_3p5()
            .border_b_1()
            .border_color(p.hairline)
            .child(content)
    }

    // -----------------------------------------------------------------------
    // Build View — airy progressive disclosure + Recent Builds rows
    // -----------------------------------------------------------------------

    fn render_build_view(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let running = self.build_status == BuildStatus::Running;
        let copy_label = if self.is_flashed("cli") {
            s.btn_copied
        } else {
            s.btn_copy_cli
        };
        let detected = detect_entry_tag(&self.form, self.sniffed_entry_tag);

        // Calm toolbar row echoing magpie's dropdown-left / minimal-actions-right header
        let toolbar = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .w(px(164.))
                    .child(Select::new(&self.preset_select).small()),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("build-import-toml")
                            .ghost()
                            .small()
                            .icon(IconName::FolderOpen)
                            .label(s.btn_import_config)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.load_toml_dialog(window, cx);
                            })),
                    )
                    .child(
                        Button::new("build-copy-cli")
                            .ghost()
                            .small()
                            .icon(if self.is_flashed("cli") {
                                IconName::Check
                            } else {
                                IconName::Copy
                            })
                            .label(copy_label)
                            .on_click(cx.listener(|this, _, _, cx| this.copy_cli(cx))),
                    ),
            );

        let captions = v_flex()
            .w_full()
            .gap_1()
            .pt_3()
            .pb_2()
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(p.ink_muted)
                    .child(s.build_caption_1),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(p.ink_faint)
                    .child(s.build_caption_2),
            );

        // Row 1: Entry file + Choose File + subtle detected framework pill
        let row_entry = Self::render_hairline_row(
            v_flex()
                .w_full()
                .gap_1p5()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.ink_secondary)
                                .child(s.lbl_entry_file),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(p.emerald_soft)
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.emerald)
                                .child(detected),
                        ),
                )
                .child(self.render_browse_input(
                    "browse-entry",
                    &self.inputs.entry_file,
                    BrowseField::EntryFile,
                    s.btn_pick_file,
                    cx,
                )),
            p,
        );

        // Row 2: App name | Mode pill | Target | Python in one balanced airy line
        let row_meta = Self::render_hairline_row(
            h_flex()
                .w_full()
                .gap_4()
                .items_end()
                .child(Self::render_field(
                    s.lbl_name,
                    Input::new(&self.inputs.name).small().cleanable(true),
                    p,
                ))
                .child(
                    v_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.ink_muted)
                                .child(s.lbl_mode),
                        )
                        .child(Self::render_segmented_pair(
                            ("mode-onefile", s.mode_onefile),
                            ("mode-onedir", s.mode_onedir),
                            self.form.mode == PackMode::Onedir,
                            p,
                            |this, _, cx| {
                                this.form.mode = PackMode::Onefile;
                                cx.notify();
                            },
                            |this, _, cx| {
                                this.form.mode = PackMode::Onedir;
                                cx.notify();
                            },
                            cx,
                        )),
                )
                .child(
                    v_flex()
                        .w(px(210.))
                        .flex_shrink_0()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.ink_muted)
                                .child(s.lbl_target),
                        )
                        .child(Select::new(&self.inputs.target).small()),
                )
                .child(
                    v_flex()
                        .w(px(96.))
                        .flex_shrink_0()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.ink_muted)
                                .child(s.lbl_python),
                        )
                        .child(Select::new(&self.inputs.python).small()),
                ),
            p,
        );

        // Row 3: Dependency source pill + concise path or uv inline fields
        let row_deps = Self::render_hairline_row(
            v_flex()
                .w_full()
                .gap_2p5()
                .child(
                    h_flex()
                        .w_full()
                        .gap_3()
                        .items_center()
                        .child(
                            div()
                                .w(px(72.))
                                .flex_shrink_0()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.ink_secondary)
                                .child(s.section_deps),
                        )
                        .child(Self::render_segmented_pair(
                            ("deps-venv", s.tab_deps_venv),
                            ("deps-uv", s.tab_deps_uv),
                            self.form.deps_mode == DepsMode::Uv,
                            p,
                            |this, _, cx| {
                                this.form.deps_mode = DepsMode::Venv;
                                cx.notify();
                            },
                            |this, _, cx| {
                                this.form.deps_mode = DepsMode::Uv;
                                cx.notify();
                            },
                            cx,
                        ))
                        .map(|el| match self.form.deps_mode {
                            DepsMode::Venv => {
                                el.child(div().flex_1().min_w_0().child(self.render_browse_input(
                                    "browse-venv",
                                    &self.inputs.venv,
                                    BrowseField::VenvDir,
                                    s.btn_browse,
                                    cx,
                                )))
                            }
                            DepsMode::Uv => el.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.))
                                    .text_color(p.ink_faint)
                                    .truncate()
                                    .child(s.deps_uv_hint),
                            ),
                        }),
                )
                .when(self.form.deps_mode == DepsMode::Uv, |el| {
                    el.child(
                        h_flex()
                            .w_full()
                            .gap_4()
                            .child(Self::render_field(
                                s.lbl_requirements,
                                self.render_browse_input(
                                    "browse-req",
                                    &self.inputs.requirements,
                                    BrowseField::RequirementsFile,
                                    s.btn_browse,
                                    cx,
                                ),
                                p,
                            ))
                            .child(Self::render_field(
                                s.lbl_dependencies,
                                Input::new(&self.inputs.dependencies)
                                    .small()
                                    .cleanable(true),
                                p,
                            )),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_4()
                            .child(Self::render_field(
                                s.lbl_index_url,
                                Input::new(&self.inputs.index_url).small().cleanable(true),
                                p,
                            ))
                            .child(
                                v_flex()
                                    .w(px(140.))
                                    .flex_shrink_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.ink_muted)
                                            .child(s.lbl_manylinux),
                                    )
                                    .child(
                                        Input::new(&self.inputs.manylinux).small().cleanable(true),
                                    ),
                            ),
                    )
                }),
            p,
        );

        // Row 4: Primary Build CTA + status + collapsed Advanced Options toggle + Logs toggle
        let status_chip = match self.build_status {
            BuildStatus::Idle => None,
            BuildStatus::Running => Some((s.status_building, p.emerald)),
            BuildStatus::Success => Some((s.status_success, p.emerald)),
            BuildStatus::Failed => Some((s.status_failed, p.rose)),
            BuildStatus::Cancelled => Some((s.status_cancelled, p.amber)),
        };

        let action_row = h_flex()
            .w_full()
            .py_4()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(p.hairline)
            .child(if running {
                Button::new("btn-cancel-build")
                    .danger()
                    .icon(IconName::Square)
                    .label(s.btn_cancel)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_build(cx)))
            } else {
                Button::new("btn-start-build")
                    .primary()
                    .icon(IconName::Play)
                    .label(s.btn_build)
                    .on_click(cx.listener(|this, _, _, cx| this.start_build(cx)))
            })
            .when_some(status_chip, |el, (txt, col)| {
                el.child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(col))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(col)
                                .child(txt),
                        )
                        .when_some(self.build_elapsed, |e, d| {
                            e.child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(p.ink_faint)
                                    .child(format_elapsed(d)),
                            )
                        }),
                )
            })
            .when_some(self.last_error.clone(), |el, err| {
                el.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(p.rose)
                        .child(err),
                )
            })
            .when(self.last_error.is_none(), |el| el.child(div().flex_1()))
            .child(
                Button::new("btn-toggle-logs")
                    .ghost()
                    .small()
                    .icon(IconName::SquareTerminal)
                    .label(if self.logs.is_empty() {
                        s.btn_logs.to_string()
                    } else {
                        format!("{} ({})", s.btn_logs, self.logs.len())
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_logs = !this.show_logs;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("btn-toggle-advanced")
                    .ghost()
                    .small()
                    .icon(if self.show_advanced {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .label(s.btn_advanced)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_advanced = !this.show_advanced;
                        cx.notify();
                    })),
            );

        let content = v_flex()
            .w_full()
            .max_w(px(940.))
            .px_7()
            .pt_2()
            .pb_10()
            .child(toolbar)
            .child(captions)
            .child(row_entry)
            .child(row_meta)
            .child(row_deps)
            .child(action_row)
            .when(self.show_advanced, |el| {
                el.child(self.render_advanced_options(s, p, cx))
            })
            .when(self.show_logs, |el| {
                el.child(self.render_log_panel(s, p, cx))
            })
            .child(self.render_recent_builds(s, p, cx));

        scroll_pane("scroll-build", &self.scroll_build, content)
    }

    fn render_advanced_options(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .py_4()
            .gap_3()
            .border_b_1()
            .border_color(p.hairline)
            .child(
                TabBar::new("tab-advanced-options")
                    .underline()
                    .selected_index(self.options_tab.to_index())
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.options_tab = OptionsTab::from_index(*ix);
                        cx.notify();
                    }))
                    .child(Tab::new().label(s.tab_opt_general))
                    .child(Tab::new().label(s.tab_opt_windows))
                    .child(Tab::new().label(s.tab_opt_linux))
                    .child(Tab::new().label(s.tab_opt_macos)),
            )
            .child(match self.options_tab {
                OptionsTab::General => self.render_general_options(s, p, cx).into_any_element(),
                OptionsTab::Windows => self.render_windows_options(s, p, cx).into_any_element(),
                OptionsTab::Linux => self.render_linux_options(s, p, cx).into_any_element(),
                OptionsTab::MacOs => self.render_macos_options(s, p, cx).into_any_element(),
            })
    }

    fn render_general_options(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap_3()
            .pt_1()
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_entry_kind,
                        Select::new(&self.inputs.entry_kind).small(),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_entry,
                        Input::new(&self.inputs.entry).small().cleanable(true),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_out_dir,
                        self.render_browse_input(
                            "browse-out-dir",
                            &self.inputs.out_dir,
                            BrowseField::OutDir,
                            s.btn_browse,
                            cx,
                        ),
                        p,
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_5()
                    .flex_wrap()
                    .py_1()
                    .child(
                        Switch::new("sw-small")
                            .small()
                            .label(s.opt_small)
                            .checked(self.form.small)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.small = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-verify")
                            .small()
                            .label(s.opt_verify)
                            .checked(self.form.verify)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.verify = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-windowed")
                            .small()
                            .label(s.opt_windowed)
                            .checked(self.form.windowed)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.windowed = *v;
                                if *v {
                                    this.form.console = false;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-console")
                            .small()
                            .label(s.opt_console)
                            .checked(self.form.console)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.console = *v;
                                if *v {
                                    this.form.windowed = false;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_5()
                    .flex_wrap()
                    .py_1()
                    .child(
                        Switch::new("sw-vdata")
                            .small()
                            .label(s.opt_virtual_data)
                            .checked(self.form.virtual_data)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.virtual_data = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-stdlib")
                            .small()
                            .label(s.opt_keep_all_stdlib)
                            .checked(self.form.keep_all_stdlib)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.keep_all_stdlib = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-tix")
                            .small()
                            .label(s.opt_keep_tix)
                            .checked(self.form.keep_tix)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.keep_tix = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-qt")
                            .small()
                            .label(s.opt_keep_all_qt)
                            .checked(self.form.keep_all_qt)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.keep_all_qt = *v;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_hidden_imports,
                        Input::new(&self.inputs.hidden_imports)
                            .small()
                            .cleanable(true),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_include_packages,
                        Input::new(&self.inputs.include_packages)
                            .small()
                            .cleanable(true),
                        p,
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_exclude_modules,
                        Input::new(&self.inputs.exclude_modules)
                            .small()
                            .cleanable(true),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_add_data,
                        Input::new(&self.inputs.add_data).small().cleanable(true),
                        p,
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_extra_bins,
                        Input::new(&self.inputs.extra_bins).small().cleanable(true),
                        p,
                    ))
                    .child(
                        h_flex()
                            .flex_1()
                            .gap_3()
                            .child(Self::render_field(
                                s.lbl_host,
                                Input::new(&self.inputs.host).small(),
                                p,
                            ))
                            .child(Self::render_field(
                                s.lbl_port,
                                Input::new(&self.inputs.port).small(),
                                p,
                            ))
                            .child(Self::render_field(
                                s.lbl_workers,
                                Input::new(&self.inputs.workers).small(),
                                p,
                            )),
                    ),
            )
    }

    fn render_windows_options(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap_3()
            .pt_1()
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_icon,
                        self.render_browse_input(
                            "browse-icon",
                            &self.inputs.icon,
                            BrowseField::IconFile,
                            s.btn_browse,
                            cx,
                        ),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_splash,
                        self.render_browse_input(
                            "browse-splash",
                            &self.inputs.splash,
                            BrowseField::SplashFile,
                            s.btn_browse,
                            cx,
                        ),
                        p,
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .items_end()
                    .child(
                        div().flex_1().pb_1().child(
                            Switch::new("sw-uac")
                                .small()
                                .label(s.opt_uac_admin)
                                .checked(self.form.uac_admin)
                                .on_change(cx.listener(|this, v: &bool, _, cx| {
                                    this.form.uac_admin = *v;
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(Self::render_field(
                        s.lbl_dpi_aware,
                        Select::new(&self.inputs.dpi_aware).small(),
                        p,
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_file_version,
                        Input::new(&self.inputs.file_version)
                            .small()
                            .cleanable(true),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_product_version,
                        Input::new(&self.inputs.product_version)
                            .small()
                            .cleanable(true),
                        p,
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_product_name,
                        Input::new(&self.inputs.product_name)
                            .small()
                            .cleanable(true),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_company_name,
                        Input::new(&self.inputs.company_name)
                            .small()
                            .cleanable(true),
                        p,
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_file_description,
                        Input::new(&self.inputs.file_description)
                            .small()
                            .cleanable(true),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_legal_copyright,
                        Input::new(&self.inputs.legal_copyright)
                            .small()
                            .cleanable(true),
                        p,
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_sign_pfx,
                        self.render_browse_input(
                            "browse-pfx",
                            &self.inputs.sign_pfx,
                            BrowseField::SignPfxFile,
                            s.btn_browse,
                            cx,
                        ),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_sign_thumbprint,
                        Input::new(&self.inputs.sign_thumbprint)
                            .small()
                            .cleanable(true),
                        p,
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_sign_timestamp,
                        Input::new(&self.inputs.sign_timestamp)
                            .small()
                            .cleanable(true),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_sign_password_env,
                        Input::new(&self.inputs.sign_password_env)
                            .small()
                            .cleanable(true),
                        p,
                    )),
            )
            .child(Self::render_field(
                s.lbl_signtool,
                self.render_browse_input(
                    "browse-signtool",
                    &self.inputs.signtool,
                    BrowseField::SigntoolFile,
                    s.btn_browse,
                    cx,
                ),
                p,
            ))
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded(px(8.))
                    .bg(p.surface_subtle)
                    .text_color(p.ink_muted)
                    .text_size(px(12.))
                    .child(CustomIcon::Shield.icon().with_size(px(13.)))
                    .child(s.sign_note),
            )
    }

    fn render_linux_options(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap_3()
            .pt_1()
            .child(
                h_flex()
                    .gap_5()
                    .flex_wrap()
                    .py_1()
                    .child(
                        Switch::new("sw-targz")
                            .small()
                            .label(s.opt_tar_gz)
                            .checked(self.form.tar_gz)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.tar_gz = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-deb")
                            .small()
                            .label(s.opt_deb)
                            .checked(self.form.deb)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.deb = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-appimage")
                            .small()
                            .label(s.opt_appimage)
                            .checked(self.form.appimage)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.appimage = *v;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_desktop_categories,
                        Input::new(&self.inputs.desktop_categories)
                            .small()
                            .cleanable(true),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_desktop_comment,
                        Input::new(&self.inputs.desktop_comment)
                            .small()
                            .cleanable(true),
                        p,
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_deb_maintainer,
                        Input::new(&self.inputs.deb_maintainer)
                            .small()
                            .cleanable(true),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_deb_depends,
                        Input::new(&self.inputs.deb_depends).small().cleanable(true),
                        p,
                    )),
            )
            .child(Self::render_field(
                s.lbl_appimagetool,
                self.render_browse_input(
                    "browse-appimagetool",
                    &self.inputs.appimagetool,
                    BrowseField::AppimagetoolFile,
                    s.btn_browse,
                    cx,
                ),
                p,
            ))
    }

    fn render_macos_options(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap_3()
            .pt_1()
            .child(
                h_flex()
                    .gap_5()
                    .flex_wrap()
                    .py_1()
                    .child(
                        Switch::new("sw-macos-bundle")
                            .small()
                            .label(s.opt_macos_bundle)
                            .checked(self.form.macos_bundle)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.macos_bundle = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-dmg")
                            .small()
                            .label(s.opt_dmg)
                            .checked(self.form.dmg)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.dmg = *v;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_bundle_id,
                        Input::new(&self.inputs.bundle_id).small().cleanable(true),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_codesign,
                        Input::new(&self.inputs.codesign).small().cleanable(true),
                        p,
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_entitlements,
                        self.render_browse_input(
                            "browse-entitlements",
                            &self.inputs.entitlements,
                            BrowseField::EntitlementsFile,
                            s.btn_browse,
                            cx,
                        ),
                        p,
                    ))
                    .child(Self::render_field(
                        s.lbl_notarize_profile,
                        Input::new(&self.inputs.notarize_profile)
                            .small()
                            .cleanable(true),
                        p,
                    )),
            )
    }

    fn render_log_panel(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono_font = cx.theme().mono_font_family.clone();
        let copy_label = if self.is_flashed("log") {
            s.btn_copied
        } else {
            s.log_copy
        };

        let log_body = v_flex()
            .w_full()
            .p_3()
            .gap_0p5()
            .font_family(mono_font)
            .text_size(px(11.5))
            .when(self.logs.is_empty(), |el| {
                el.child(div().text_color(p.ink_faint).child(s.log_empty))
            })
            .children(self.logs.iter().map(|line| {
                let color = match line.level {
                    LogLevel::Success => p.emerald,
                    LogLevel::Warn => p.amber,
                    LogLevel::Error => p.rose,
                    LogLevel::Normal => p.ink_secondary,
                };
                div().text_color(color).child(line.text.clone())
            }));

        v_flex()
            .w_full()
            .mt_4()
            .h(px(220.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.hairline)
            .bg(p.surface_subtle)
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(34.))
                    .flex_shrink_0()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(p.hairline)
                    .child(
                        Icon::new(IconName::SquareTerminal)
                            .with_size(px(13.))
                            .text_color(p.ink_muted),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .child(format!("{} ({})", s.log_title, self.logs.len())),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("btn-copy-log")
                            .ghost()
                            .xsmall()
                            .icon(if self.is_flashed("log") {
                                IconName::Check
                            } else {
                                IconName::Copy
                            })
                            .label(copy_label)
                            .on_click(cx.listener(|this, _, _, cx| this.copy_logs(cx))),
                    )
                    .child(
                        Button::new("btn-clear-log")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Delete)
                            .label(s.btn_clear)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.logs.clear();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("btn-close-log")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_logs = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(scroll_pane("scroll-logs", &self.scroll_logs, log_body))
    }

    fn render_recent_builds(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let now = now_unix_secs();

        v_flex()
            .w_full()
            .pt_6()
            .child(
                h_flex()
                    .w_full()
                    .pb_2p5()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(p.hairline)
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.ink)
                            .child(s.recent_builds_title),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(p.ink_faint)
                            .child(format!(
                                "{} {}",
                                self.history.len(),
                                s.recent_builds_count_suffix
                            )),
                    ),
            )
            .when(self.history.is_empty(), |el| {
                el.child(
                    div()
                        .py_7()
                        .text_size(px(12.5))
                        .text_color(p.ink_faint)
                        .child(s.recent_builds_empty),
                )
            })
            .children(self.history.iter().enumerate().map(|(ix, entry)| {
                let rel = format_relative_time(entry.timestamp_secs, now, self.settings.lang);
                let mode_lbl = if entry.mode == "onedir" {
                    s.mode_onedir
                } else {
                    s.mode_onefile
                };
                let meta = format!(
                    "{rel} · {} · Python {} · {mode_lbl}",
                    entry.target, entry.python
                );
                let right_primary = entry
                    .size_bytes
                    .map(format_bytes)
                    .unwrap_or_else(|| "—".to_string());
                let right_sub = if entry.success {
                    if entry.verified {
                        format!("{:.2}s · {}", entry.elapsed_secs, s.card_verified)
                    } else {
                        format!("{:.2}s", entry.elapsed_secs)
                    }
                } else {
                    s.card_build_failed.to_string()
                };
                let right_color = if entry.success { p.emerald } else { p.rose };
                let out_path_open = PathBuf::from(&entry.output_path);
                let out_path_inspect = out_path_open.clone();
                let out_path_run = out_path_open.clone();
                let can_act = entry.success;

                h_flex()
                    .id(("history-row", ix))
                    .w_full()
                    .py_3()
                    .px_2()
                    .gap_4()
                    .items_center()
                    .border_b_1()
                    .border_color(p.hairline)
                    .hover(|st| st.bg(p.surface_hover))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.ink)
                                    .truncate()
                                    .child(entry.app_name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(p.ink_muted)
                                    .truncate()
                                    .child(meta),
                            ),
                    )
                    .when(can_act, |el| {
                        el.child(
                            h_flex()
                                .gap_0p5()
                                .flex_shrink_0()
                                .child(
                                    Button::new(("hist-open", ix))
                                        .ghost()
                                        .xsmall()
                                        .label(s.btn_open_short)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_path(&out_path_open, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("hist-inspect", ix))
                                        .ghost()
                                        .xsmall()
                                        .label(s.btn_inspect_short)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.inspect_path(out_path_inspect.clone(), window, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("hist-run", ix))
                                        .ghost()
                                        .xsmall()
                                        .label(s.btn_run_short)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.run_app_path(&out_path_run, cx);
                                        })),
                                ),
                        )
                    })
                    .child(
                        v_flex()
                            .w(px(110.))
                            .flex_shrink_0()
                            .items_end()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.ink)
                                    .child(right_primary),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(right_color)
                                    .child(right_sub),
                            ),
                    )
            }))
    }

    // -----------------------------------------------------------------------
    // Config View
    // -----------------------------------------------------------------------

    fn render_config_view(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono_font = cx.theme().mono_font_family.clone();
        let toml_text = to_toml_string(&self.form);
        let cli_text = format_cli_command(&self.form);
        let copy_toml_label = if self.is_flashed("toml") {
            s.btn_copied
        } else {
            s.btn_copy_toml
        };
        let copy_cli_label = if self.is_flashed("cli") {
            s.btn_copied
        } else {
            s.btn_copy_cli
        };

        let content = v_flex()
            .w_full()
            .max_w(px(940.))
            .px_7()
            .pt_2()
            .pb_10()
            .gap_4()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.ink)
                            .child(s.config_title),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new("cfg-init")
                                    .ghost()
                                    .small()
                                    .icon(CustomIcon::Sparkles.icon())
                                    .label(s.btn_init_toml)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.init_toml_action(cx);
                                    })),
                            )
                            .child(
                                Button::new("cfg-load")
                                    .outline()
                                    .small()
                                    .icon(IconName::FolderOpen)
                                    .label(s.btn_import_config)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.load_toml_dialog(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("cfg-save")
                                    .primary()
                                    .small()
                                    .icon(CustomIcon::Save.icon())
                                    .label(s.btn_save_toml)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.save_toml_dialog(cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(p.ink_muted)
                    .child(s.config_note),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .pt_2()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.ink_secondary)
                                    .child(s.config_toml_heading),
                            )
                            .child(
                                Button::new("cfg-copy-toml")
                                    .ghost()
                                    .small()
                                    .icon(if self.is_flashed("toml") {
                                        IconName::Check
                                    } else {
                                        IconName::Copy
                                    })
                                    .label(copy_toml_label)
                                    .on_click(cx.listener(|this, _, _, cx| this.copy_toml(cx))),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .p_4()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(p.hairline)
                            .bg(p.surface_subtle)
                            .font_family(mono_font.clone())
                            .text_size(px(12.))
                            .text_color(p.ink)
                            .overflow_x_scrollbar()
                            .child(toml_text),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .pt_2()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.ink_secondary)
                                    .child(s.config_cli_heading),
                            )
                            .child(
                                Button::new("cfg-copy-cli")
                                    .ghost()
                                    .small()
                                    .icon(if self.is_flashed("cli") {
                                        IconName::Check
                                    } else {
                                        IconName::Copy
                                    })
                                    .label(copy_cli_label)
                                    .on_click(cx.listener(|this, _, _, cx| this.copy_cli(cx))),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .p_4()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(p.hairline)
                            .bg(p.surface_subtle)
                            .font_family(mono_font)
                            .text_size(px(12.))
                            .text_color(p.ink)
                            .overflow_x_scrollbar()
                            .child(cli_text),
                    ),
            );

        scroll_pane("scroll-config", &self.scroll_config, content)
    }

    // -----------------------------------------------------------------------
    // Inspect View
    // -----------------------------------------------------------------------

    fn render_metric_cell(
        label: &'static str,
        value: String,
        with_divider: bool,
        p: Palette,
    ) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_w_0()
            .px_3()
            .py_2()
            .gap_0p5()
            .when(with_divider, |el| el.border_l_1().border_color(p.hairline))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(p.ink_muted)
                    .child(label),
            )
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.ink)
                    .truncate()
                    .child(value),
            )
    }

    fn render_inspect_view(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono_font = cx.theme().mono_font_family.clone();
        let filter = self
            .inspect_filter_input
            .read(cx)
            .value()
            .to_ascii_lowercase();

        let content = v_flex()
            .w_full()
            .max_w(px(940.))
            .px_7()
            .pt_2()
            .pb_10()
            .gap_4()
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        Input::new(&self.inspect_path_input)
                            .small()
                            .cleanable(true)
                            .flex_1(),
                    )
                    .child(
                        Button::new("inspect-browse")
                            .outline()
                            .small()
                            .label(s.btn_browse)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.browse_field_in(BrowseField::InspectPath, window, cx);
                            })),
                    )
                    .child(
                        Button::new("inspect-run")
                            .primary()
                            .small()
                            .loading(self.inspect_loading)
                            .icon(IconName::Search)
                            .label(s.btn_inspect)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_inspect_from_input(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(p.ink_muted)
                    .child(s.inspect_caption),
            )
            .when_some(self.inspect_error.clone(), |el, err| {
                el.child(
                    div()
                        .py_2p5()
                        .px_3()
                        .rounded(px(8.))
                        .bg(p.surface_subtle)
                        .text_size(px(12.))
                        .text_color(p.rose)
                        .child(err),
                )
            })
            .map(|el| match &self.inspect_report {
                None => el.child(
                    v_flex()
                        .w_full()
                        .py_12()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .border_t_1()
                        .border_color(p.hairline)
                        .text_color(p.ink_faint)
                        .child(CustomIcon::BrandMark.icon().with_size(px(20.)))
                        .child(div().text_size(px(12.5)).child(s.inspect_empty)),
                ),
                Some(report) => {
                    let matched: Vec<_> = report
                        .entries
                        .iter()
                        .filter(|e| {
                            filter.is_empty()
                                || e.path.to_ascii_lowercase().contains(&filter)
                                || e.kind.to_ascii_lowercase().contains(&filter)
                        })
                        .collect();
                    let total_matched = matched.len();
                    let shown: Vec<_> = matched.into_iter().take(MAX_INSPECT_ROWS).collect();

                    el.child(
                        h_flex()
                            .w_full()
                            .py_2()
                            .border_y_1()
                            .border_color(p.hairline)
                            .child(Self::render_metric_cell(
                                s.inspect_summary_app,
                                format!("{} ({})", report.app_name, report.mode),
                                false,
                                p,
                            ))
                            .child(Self::render_metric_cell(
                                s.inspect_summary_target,
                                report.target.clone(),
                                true,
                                p,
                            ))
                            .child(Self::render_metric_cell(
                                s.inspect_summary_python,
                                report.python_version.clone(),
                                true,
                                p,
                            ))
                            .child(Self::render_metric_cell(
                                s.inspect_summary_entries,
                                report.entries_total.to_string(),
                                true,
                                p,
                            ))
                            .child(Self::render_metric_cell(
                                s.inspect_summary_stub,
                                format_bytes(report.stub_offset),
                                true,
                                p,
                            )),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .pt_2()
                            .child(
                                div()
                                    .pb_2()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.ink)
                                    .child(s.inspect_groups_title),
                            )
                            .child(
                                h_flex()
                                    .px_2()
                                    .pb_1p5()
                                    .border_b_1()
                                    .border_color(p.hairline)
                                    .text_size(px(11.5))
                                    .text_color(p.ink_faint)
                                    .child(div().w(px(120.)).child(s.inspect_col_kind))
                                    .child(div().w(px(72.)).child(s.inspect_col_count))
                                    .child(div().w(px(110.)).child(s.inspect_col_raw))
                                    .child(div().w(px(110.)).child(s.inspect_col_packed))
                                    .child(div().flex_1().child(s.inspect_col_ratio)),
                            )
                            .children(report.groups.iter().map(|g| {
                                let pct = g.ratio.clamp(0.0, 100.0) as f32;
                                h_flex()
                                    .px_2()
                                    .py_2()
                                    .items_center()
                                    .border_b_1()
                                    .border_color(p.hairline)
                                    .text_size(px(12.))
                                    .child(
                                        div()
                                            .w(px(120.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.ink)
                                            .child(g.kind.clone()),
                                    )
                                    .child(
                                        div()
                                            .w(px(72.))
                                            .text_color(p.ink_secondary)
                                            .child(g.count.to_string()),
                                    )
                                    .child(
                                        div()
                                            .w(px(110.))
                                            .text_color(p.ink_muted)
                                            .child(format_bytes(g.raw_bytes)),
                                    )
                                    .child(
                                        div()
                                            .w(px(110.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.ink)
                                            .child(format_bytes(g.packed_bytes)),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .gap_2p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .h(px(4.))
                                                    .rounded_full()
                                                    .bg(p.hairline)
                                                    .child(
                                                        div()
                                                            .h_full()
                                                            .rounded_full()
                                                            .bg(p.emerald_bright)
                                                            .w(relative(pct / 100.0)),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .w(px(48.))
                                                    .text_color(p.emerald)
                                                    .child(format!("{:.1}%", g.ratio)),
                                            ),
                                    )
                            })),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .pt_3()
                            .child(
                                h_flex()
                                    .pb_2p5()
                                    .gap_3()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.ink)
                                            .child(s.inspect_entries_title),
                                    )
                                    .child(
                                        Input::new(&self.inspect_filter_input)
                                            .small()
                                            .cleanable(true)
                                            .flex_1(),
                                    )
                                    .child(div().text_size(px(12.)).text_color(p.ink_faint).child(
                                        format!(
                                            "{} {} / {}",
                                            s.inspect_showing_prefix,
                                            shown.len(),
                                            total_matched
                                        ),
                                    )),
                            )
                            .children(shown.into_iter().map(|e| {
                                h_flex()
                                    .px_2()
                                    .py_1p5()
                                    .gap_3()
                                    .items_center()
                                    .border_b_1()
                                    .border_color(p.hairline)
                                    .hover(|st| st.bg(p.surface_hover))
                                    .text_size(px(12.))
                                    .child(
                                        div()
                                            .w(px(76.))
                                            .text_color(p.ink_muted)
                                            .child(e.kind.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(mono_font.clone())
                                            .text_color(p.ink)
                                            .child(e.path.clone()),
                                    )
                                    .child(
                                        div()
                                            .w(px(82.))
                                            .text_color(p.ink_faint)
                                            .child(format_bytes(e.raw_bytes)),
                                    )
                                    .child(
                                        div()
                                            .w(px(82.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.ink)
                                            .child(format_bytes(e.packed_bytes)),
                                    )
                            })),
                    )
                }
            });

        scroll_pane("scroll-inspect", &self.scroll_inspect, content)
    }

    // -----------------------------------------------------------------------
    // Doctor View — calm flat hairline rows like magpie
    // -----------------------------------------------------------------------

    fn render_doctor_view(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let content = v_flex()
            .w_full()
            .max_w(px(940.))
            .px_7()
            .pt_2()
            .pb_10()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .w(px(236.))
                            .child(Select::new(&self.doctor_target_select).small()),
                    )
                    .child(
                        Button::new("doctor-refresh")
                            .outline()
                            .small()
                            .loading(self.doctor_loading)
                            .disabled(self.doctor_loading)
                            .icon(IconName::RefreshCw)
                            .label(s.btn_refresh)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_doctor_async(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(p.ink_muted)
                    .pb_1()
                    .child(s.doctor_caption),
            )
            .when_some(self.doctor_error.clone(), |el, err| {
                el.child(
                    div()
                        .py_2p5()
                        .px_3()
                        .rounded(px(8.))
                        .bg(p.surface_subtle)
                        .text_size(px(12.))
                        .text_color(p.rose)
                        .child(err),
                )
            })
            .map(|el| match (&self.doctor_report, self.doctor_loading) {
                (None, true) => el.child(
                    div()
                        .py_8()
                        .border_t_1()
                        .border_color(p.hairline)
                        .text_size(px(12.5))
                        .text_color(p.ink_muted)
                        .child(s.doctor_running),
                ),
                (None, false) => el.child(
                    div()
                        .py_8()
                        .border_t_1()
                        .border_color(p.hairline)
                        .text_size(px(12.5))
                        .text_color(p.ink_faint)
                        .child(s.doctor_empty),
                ),
                (Some(report), _) => {
                    let dot_stat = |color: Hsla, label: &'static str, count: usize| {
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(color))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(p.ink_muted)
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.ink)
                                    .child(count.to_string()),
                            )
                    };

                    el.child(
                        h_flex()
                            .w_full()
                            .py_2p5()
                            .gap_5()
                            .border_y_1()
                            .border_color(p.hairline)
                            .child(dot_stat(p.emerald_bright, s.doctor_ok, report.summary.ok))
                            .child(dot_stat(p.amber, s.doctor_warn, report.summary.warn))
                            .child(dot_stat(p.ink_faint, s.doctor_info, report.summary.info))
                            .child(dot_stat(p.rose, s.doctor_miss, report.summary.miss)),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .py_1p5()
                            .border_b_1()
                            .border_color(p.hairline)
                            .child(
                                v_flex()
                                    .flex_grow(1.)
                                    .flex_shrink(1.)
                                    .flex_basis(relative(0.55))
                                    .min_w_0()
                                    .px_3()
                                    .py_2()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(p.ink_muted)
                                            .child(s.doctor_cache_label),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.ink)
                                            .truncate()
                                            .child(report.cache_dir.clone()),
                                    ),
                            )
                            .child(Self::render_metric_cell(
                                s.doctor_runtimes_label,
                                report.cached_runtimes.len().to_string(),
                                true,
                                p,
                            ))
                            .child(Self::render_metric_cell(
                                s.doctor_stubs_label,
                                report.cached_stubs.len().to_string(),
                                true,
                                p,
                            )),
                    )
                    .child(v_flex().w_full().children(
                        report.checks.iter().map(|chk| {
                            let (dot_color, status_label, status_color) = match chk.status.as_str()
                            {
                                "ok" => (p.emerald_bright, s.doctor_ok, p.emerald),
                                "warn" => (p.amber, s.doctor_warn, p.amber),
                                "miss" => (p.rose, s.doctor_miss, p.rose),
                                _ => (p.ink_faint, s.doctor_info, p.ink_muted),
                            };
                            h_flex()
                                .w_full()
                                .py_3()
                                .px_2()
                                .gap_3()
                                .items_center()
                                .border_b_1()
                                .border_color(p.hairline)
                                .hover(|st| st.bg(p.surface_hover))
                                .child(
                                    div()
                                        .w(px(7.))
                                        .h(px(7.))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(dot_color),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.ink)
                                                .child(chk.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(p.ink_muted)
                                                .truncate()
                                                .child(chk.detail.clone()),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .flex_shrink_0()
                                        .items_end()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(status_color)
                                                .child(status_label),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(p.ink_faint)
                                                .child(chk.category.clone()),
                                        ),
                                )
                        }),
                    ))
                }
            });

        scroll_pane("scroll-doctor", &self.scroll_doctor, content)
    }

    // -----------------------------------------------------------------------
    // Settings View — persisted preferences
    // -----------------------------------------------------------------------

    fn render_setting_row(
        title: &'static str,
        hint: String,
        control: impl IntoElement,
        p: Palette,
    ) -> impl IntoElement {
        h_flex()
            .w_full()
            .py_4()
            .gap_6()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(p.hairline)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(p.ink_muted)
                            .truncate()
                            .child(hint),
                    ),
            )
            .child(div().flex_shrink_0().child(control))
    }

    fn render_settings_view(
        &self,
        s: &'static Strings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cli_display = match &self.cli_path {
            Some(path) => path.display().to_string(),
            None => s.settings_cli_auto.to_string(),
        };

        let content = v_flex()
            .w_full()
            .max_w(px(760.))
            .px_7()
            .pt_2()
            .pb_10()
            .child(
                v_flex()
                    .pb_3()
                    .gap_1()
                    .border_b_1()
                    .border_color(p.hairline)
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.ink)
                            .child(s.settings_title),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(p.ink_muted)
                            .child(s.settings_caption),
                    ),
            )
            .child(Self::render_setting_row(
                s.settings_theme,
                s.settings_theme_hint.to_string(),
                Self::render_segmented_pair(
                    ("set-theme-light", s.theme_to_light),
                    ("set-theme-dark", s.theme_to_dark),
                    self.settings.is_dark,
                    p,
                    |this, _, cx| this.set_theme(false, cx),
                    |this, _, cx| this.set_theme(true, cx),
                    cx,
                ),
                p,
            ))
            .child(Self::render_setting_row(
                s.settings_lang,
                s.settings_lang_hint.to_string(),
                Self::render_segmented_pair(
                    ("set-lang-zh", s.settings_lang_zh),
                    ("set-lang-en", s.settings_lang_en),
                    self.settings.lang == Lang::En,
                    p,
                    |this, window, cx| this.set_lang(Lang::Zh, window, cx),
                    |this, window, cx| this.set_lang(Lang::En, window, cx),
                    cx,
                ),
                p,
            ))
            .child(Self::render_setting_row(
                s.settings_cli,
                cli_display,
                h_flex()
                    .gap_1p5()
                    .child(
                        Button::new("set-cli-auto")
                            .ghost()
                            .small()
                            .label(s.btn_reset_auto)
                            .on_click(cx.listener(|this, _, _, cx| this.reset_cli_auto(cx))),
                    )
                    .child(
                        Button::new("set-cli-browse")
                            .outline()
                            .small()
                            .label(s.btn_locate_cli)
                            .on_click(cx.listener(|this, _, _, cx| this.locate_cli_dialog(cx))),
                    ),
                p,
            ))
            .child(Self::render_setting_row(
                s.settings_out_dir,
                s.settings_out_dir_hint.to_string(),
                h_flex()
                    .w(px(260.))
                    .gap_2()
                    .items_center()
                    .child(
                        Input::new(&self.settings_out_dir_input)
                            .small()
                            .cleanable(true)
                            .flex_1(),
                    )
                    .child(
                        Button::new("set-out-browse")
                            .outline()
                            .small()
                            .label(s.btn_browse)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.browse_field_in(BrowseField::SettingsOutDir, window, cx);
                            })),
                    ),
                p,
            ))
            .child(Self::render_setting_row(
                s.settings_history,
                format!(
                    "{} ({} {})",
                    s.settings_history_hint,
                    self.history.len(),
                    s.recent_builds_count_suffix
                ),
                Button::new("set-clear-history")
                    .outline()
                    .small()
                    .disabled(self.history.is_empty())
                    .label(s.btn_clear_history)
                    .on_click(cx.listener(|this, _, _, cx| this.clear_history(cx))),
                p,
            ));

        scroll_pane("scroll-settings", &self.scroll_settings, content)
    }
}

impl Render for OnepackApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.strings();
        let p = self.palette();
        let body = match self.nav {
            NavView::Build => self.render_build_view(s, p, cx).into_any_element(),
            NavView::Config => self.render_config_view(s, p, cx).into_any_element(),
            NavView::Inspect => self.render_inspect_view(s, p, cx).into_any_element(),
            NavView::Doctor => self.render_doctor_view(s, p, cx).into_any_element(),
            NavView::Settings => self.render_settings_view(s, p, cx).into_any_element(),
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(!window.is_maximized(), |el| {
                el.border_1().border_color(p.sidebar_border)
            })
            .bg(p.canvas)
            .text_color(p.ink)
            .child(self.render_titlebar(window, s, p, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(self.render_sidebar(s, p, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .bg(p.canvas)
                            .child(body),
                    ),
            )
    }
}
