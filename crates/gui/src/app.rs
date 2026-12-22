//! Modern `gpui-kit` desktop interface for `fast-onepack`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IndexPath, Sizable as _, Theme, ThemeMode, h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{Lang, Strings};
use crate::model::{
    BuildForm, DPI_AWARE_MODES, DepsMode, DoctorReport, DpiAware, ENTRY_KINDS, EntryKind,
    InspectReport, LogLevel, LogLine, PYTHON_VERSIONS, PackMode, Preset, SUPPORTED_TARGETS,
    build_cli_args, classify_log_line, expected_output_path, format_bytes, format_cli_command,
    format_elapsed, from_toml_str, host_target, to_toml_string,
};
use crate::runner::{
    BuildEvent, BuildHandle, detect_cli_version, launch_output, locate_cli, run_doctor, run_init,
    run_inspect, spawn_build,
};

const MAX_LOG_LINES: usize = 2000;
const MAX_INSPECT_ROWS: usize = 250;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum NavView {
    #[default]
    Build,
    Config,
    Inspect,
    Doctor,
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
    lang: Lang,
    is_dark: bool,
    nav: NavView,
    options_tab: OptionsTab,
    form: BuildForm,
    inputs: FormInputs,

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

    // Feedback toast/indicator in top bar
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

    // Active subscriptions
    _subscriptions: Vec<Subscription>,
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

impl OnepackApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let lang = Lang::default();
        let s = lang.t();
        let form = BuildForm::default();

        let cli_path = locate_cli(None);
        let cli_version = cli_path.as_deref().and_then(detect_cli_version);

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

        let inspect_path_input = make_input(s.inspect_ph_path, "", window, cx);
        let inspect_filter_input = make_input(s.inspect_filter_ph, "", window, cx);
        let doctor_target_select = make_select(SUPPORTED_TARGETS, host_target(), window, cx);

        let mut subs = Vec::new();
        // Keep form synchronized when key inputs change so Config view stays live.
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
                    cx.notify();
                }
            }));
        }
        subs.push(
            cx.subscribe(&inspect_filter_input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );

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

        Self {
            lang,
            is_dark: true,
            nav: NavView::Build,
            options_tab: OptionsTab::General,
            form,
            inputs,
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
            _subscriptions: subs,
        }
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

    fn toggle_lang(&mut self, cx: &mut Context<Self>) {
        self.lang = self.lang.toggle();
        cx.notify();
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.is_dark = !self.is_dark;
        let mode = if self.is_dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(mode, None, cx);
        cx.notify();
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
        self.form.apply_preset(preset);
        self.apply_form_to_inputs(window, cx);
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
            let _ = this.update(cx, |view, cx| {
                view.cli_path = Some(path);
                view.cli_version = ver;
                view.last_error = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn browse_field_in(&mut self, field: BrowseField, window: &mut Window, cx: &mut Context<Self>) {
        let is_dir = matches!(field, BrowseField::OutDir | BrowseField::VenvDir);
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
            self.last_error = Some(self.lang.t().err_no_cli.to_string());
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
        let s = self.lang.t();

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
                                    if cancelled {
                                        view.build_status = BuildStatus::Cancelled;
                                        view.push_log(
                                            "Build cancelled by user.".to_string(),
                                            LogLevel::Warn,
                                        );
                                    } else if success {
                                        view.build_status = BuildStatus::Success;
                                        view.last_output = Some(predicted.clone());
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

    fn open_output(&self, cx: &mut Context<Self>) {
        if let Some(path) = &self.last_output {
            cx.reveal_path(path);
        }
    }

    fn inspect_last_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.last_output.clone() else {
            return;
        };
        let text = path.display().to_string();
        self.inspect_path_input
            .update(cx, |state, cx| state.set_value(text, window, cx));
        self.nav = NavView::Inspect;
        self.run_inspect_async(path, cx);
        cx.notify();
    }

    fn run_app_output(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = &self.last_output
            && let Err(err) = launch_output(path)
        {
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
            self.inspect_error = Some(self.lang.t().err_no_cli.to_string());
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
            self.doctor_error = Some(self.lang.t().err_no_cli.to_string());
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
    // UI building blocks
    // -----------------------------------------------------------------------

    fn render_top_bar(&self, s: &'static Strings, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let copy_label = if self.is_flashed("cli") {
            s.btn_copied
        } else {
            s.btn_copy_cli
        };

        h_flex()
            .h(px(52.))
            .flex_shrink_0()
            .px_4()
            .gap_3()
            .items_center()
            .bg(theme.title_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(28.))
                            .h(px(28.))
                            .rounded_md()
                            .bg(theme.primary)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(theme.primary_foreground)
                            .child(Icon::new(IconName::Package).small()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child("fast-onepack"),
                    )
                    .child(Tag::primary().outline().rounded_full().child(s.brand_badge))
                    .when_some(self.cli_version.clone(), |el, ver| {
                        el.child(Tag::secondary().rounded_full().child(ver))
                    }),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        Button::new("btn-lang-toggle")
                            .ghost()
                            .small()
                            .icon(IconName::Languages)
                            .label(s.lang_toggle)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_lang(cx))),
                    )
                    .child(
                        Button::new("btn-theme-toggle")
                            .ghost()
                            .small()
                            .icon(if self.is_dark {
                                IconName::Sun
                            } else {
                                IconName::Moon
                            })
                            .label(if self.is_dark {
                                s.theme_to_light
                            } else {
                                s.theme_to_dark
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx))),
                    )
                    .child(div().w(px(1.)).h(px(18.)).bg(theme.border).mx_1())
                    .child(
                        Button::new("btn-load-toml")
                            .outline()
                            .small()
                            .icon(IconName::FolderOpen)
                            .label(s.btn_load_toml)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.load_toml_dialog(window, cx);
                            })),
                    )
                    .child(
                        Button::new("btn-save-toml")
                            .outline()
                            .small()
                            .icon(IconName::Save)
                            .label(s.btn_save_toml)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_toml_dialog(cx);
                            })),
                    )
                    .child(
                        Button::new("btn-copy-cli-top")
                            .secondary()
                            .small()
                            .icon(if self.is_flashed("cli") {
                                IconName::Check
                            } else {
                                IconName::Copy
                            })
                            .label(copy_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.copy_cli(cx);
                            })),
                    ),
            )
    }

    fn render_sidebar(&self, s: &'static Strings, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let nav_items = [
            (NavView::Build, "nav-build", IconName::Hammer, s.nav_build),
            (
                NavView::Config,
                "nav-config",
                IconName::FileCode,
                s.nav_config,
            ),
            (
                NavView::Inspect,
                "nav-inspect",
                IconName::Search,
                s.nav_inspect,
            ),
            (
                NavView::Doctor,
                "nav-doctor",
                IconName::Stethoscope,
                s.nav_doctor,
            ),
        ];

        let cli_ok = self.cli_path.is_some();
        let cli_hint = match &self.cli_path {
            Some(p) => p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("fast-onepack")
                .to_string(),
            None => s.cli_missing_hint.to_string(),
        };

        v_flex()
            .w(px(204.))
            .flex_shrink_0()
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .p_3()
            .gap_1()
            .children(nav_items.into_iter().map(|(target, id, icon, label)| {
                let active = self.nav == target;
                let bg = if active {
                    theme.sidebar_accent
                } else {
                    transparent_black()
                };
                let fg = if active {
                    theme.sidebar_accent_foreground
                } else {
                    theme.muted_foreground
                };
                h_flex()
                    .id(id)
                    .h(px(36.))
                    .px_3()
                    .gap_2p5()
                    .items_center()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(bg)
                    .text_color(fg)
                    .hover(|st| st.bg(theme.sidebar_accent))
                    .on_click(cx.listener(move |this, _, _, cx| this.switch_nav(target, cx)))
                    .child(Icon::new(icon).small())
                    .child(
                        div()
                            .text_sm()
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .child(label),
                    )
            }))
            .child(div().flex_1())
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().w(px(8.)).h(px(8.)).rounded_full().bg(if cli_ok {
                                theme.success
                            } else {
                                theme.danger
                            }))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(if cli_ok { s.cli_ready } else { s.cli_missing }),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(match &self.cli_version {
                                Some(ver) => format!("{cli_hint} · {ver}"),
                                None => cli_hint,
                            }),
                    )
                    .child(
                        Button::new("btn-locate-cli")
                            .outline()
                            .small()
                            .icon(IconName::FolderOpen)
                            .label(s.btn_locate_cli)
                            .on_click(cx.listener(|this, _, _, cx| this.locate_cli_dialog(cx))),
                    ),
            )
    }

    fn render_card(&self, title: &'static str, cx: &App) -> Div {
        let theme = cx.theme();
        v_flex()
            .w_full()
            .p_4()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(title),
            )
    }

    fn render_field(label: &'static str, control: impl IntoElement, cx: &App) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(control)
    }

    fn render_browse_input(
        &self,
        id: &'static str,
        input: &Entity<InputState>,
        field: BrowseField,
        s: &'static Strings,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        h_flex()
            .gap_2()
            .items_center()
            .child(Input::new(input).cleanable(true).flex_1())
            .child(
                Button::new(id)
                    .outline()
                    .small()
                    .label(s.btn_browse)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.browse_field_in(field, window, cx);
                    })),
            )
    }

    fn render_build_view(&self, s: &'static Strings, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let presets_bar = h_flex()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .mr_1()
                    .child(s.presets_label),
            )
            .child(
                Button::new("preset-fastapi")
                    .outline()
                    .small()
                    .icon(IconName::Rocket)
                    .label(s.preset_fastapi)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.apply_preset(Preset::FastApi, window, cx);
                    })),
            )
            .child(
                Button::new("preset-gui")
                    .outline()
                    .small()
                    .icon(IconName::Monitor)
                    .label(s.preset_gui)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.apply_preset(Preset::GuiApp, window, cx);
                    })),
            )
            .child(
                Button::new("preset-cli")
                    .outline()
                    .small()
                    .icon(IconName::Terminal)
                    .label(s.preset_cli)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.apply_preset(Preset::CliScript, window, cx);
                    })),
            )
            .child(
                Button::new("preset-linux")
                    .outline()
                    .small()
                    .icon(IconName::Cpu)
                    .label(s.preset_cross_linux)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.apply_preset(Preset::CrossLinux, window, cx);
                    })),
            );

        let core_card = self
            .render_card(s.section_core, cx)
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_entry_file,
                        self.render_browse_input(
                            "browse-entry",
                            &self.inputs.entry_file,
                            BrowseField::EntryFile,
                            s,
                            cx,
                        ),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_name,
                        Input::new(&self.inputs.name).cleanable(true),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_entry_kind,
                        Select::new(&self.inputs.entry_kind),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_entry,
                        Input::new(&self.inputs.entry).cleanable(true),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_mode,
                        TabBar::new("tab-mode")
                            .segmented()
                            .selected_index(self.form.mode.to_index())
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.form.mode = PackMode::from_index(*ix);
                                cx.notify();
                            }))
                            .child(Tab::new().label(s.mode_onefile))
                            .child(Tab::new().label(s.mode_onedir)),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_target,
                        Select::new(&self.inputs.target),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_python,
                        Select::new(&self.inputs.python),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_out_dir,
                        self.render_browse_input(
                            "browse-out-dir",
                            &self.inputs.out_dir,
                            BrowseField::OutDir,
                            s,
                            cx,
                        ),
                        cx,
                    )),
            );

        let deps_card = v_flex()
            .w_full()
            .p_4()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(s.section_deps),
                    )
                    .child(
                        TabBar::new("tab-deps-mode")
                            .segmented()
                            .selected_index(self.form.deps_mode.to_index())
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.form.deps_mode = DepsMode::from_index(*ix);
                                cx.notify();
                            }))
                            .child(Tab::new().label(s.tab_deps_venv))
                            .child(Tab::new().label(s.tab_deps_uv)),
                    ),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(
                match self.form.deps_mode {
                    DepsMode::Venv => s.deps_venv_hint,
                    DepsMode::Uv => s.deps_uv_hint,
                },
            ))
            .map(|el| match self.form.deps_mode {
                DepsMode::Venv => el.child(Self::render_field(
                    s.lbl_venv,
                    self.render_browse_input(
                        "browse-venv",
                        &self.inputs.venv,
                        BrowseField::VenvDir,
                        s,
                        cx,
                    ),
                    cx,
                )),
                DepsMode::Uv => el
                    .child(
                        h_flex()
                            .gap_4()
                            .child(Self::render_field(
                                s.lbl_requirements,
                                self.render_browse_input(
                                    "browse-req",
                                    &self.inputs.requirements,
                                    BrowseField::RequirementsFile,
                                    s,
                                    cx,
                                ),
                                cx,
                            ))
                            .child(Self::render_field(
                                s.lbl_dependencies,
                                Input::new(&self.inputs.dependencies).cleanable(true),
                                cx,
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_4()
                            .child(Self::render_field(
                                s.lbl_index_url,
                                Input::new(&self.inputs.index_url).cleanable(true),
                                cx,
                            ))
                            .child(Self::render_field(
                                s.lbl_manylinux,
                                Input::new(&self.inputs.manylinux).cleanable(true),
                                cx,
                            )),
                    ),
            });

        let options_card = v_flex()
            .w_full()
            .p_4()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(s.section_options),
                    )
                    .child(
                        TabBar::new("tab-options")
                            .segmented()
                            .selected_index(self.options_tab.to_index())
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.options_tab = OptionsTab::from_index(*ix);
                                cx.notify();
                            }))
                            .child(Tab::new().label(s.tab_opt_general))
                            .child(Tab::new().label(s.tab_opt_windows))
                            .child(Tab::new().label(s.tab_opt_linux))
                            .child(Tab::new().label(s.tab_opt_macos)),
                    ),
            )
            .child(match self.options_tab {
                OptionsTab::General => self.render_general_options(s, cx).into_any_element(),
                OptionsTab::Windows => self.render_windows_options(s, cx).into_any_element(),
                OptionsTab::Linux => self.render_linux_options(s, cx).into_any_element(),
                OptionsTab::MacOs => self.render_macos_options(s, cx).into_any_element(),
            });

        v_flex()
            .flex_1()
            .min_h_0()
            .child(
                div().flex_1().min_h_0().overflow_y_scrollbar().child(
                    v_flex()
                        .p_5()
                        .gap_4()
                        .child(presets_bar)
                        .child(core_card)
                        .child(deps_card)
                        .child(options_card),
                ),
            )
            .child(self.render_action_bar(s, cx))
            .when(self.show_logs, |el| {
                el.child(self.render_log_console(s, cx))
            })
    }

    fn render_general_options(
        &self,
        s: &'static Strings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_6()
                    .flex_wrap()
                    .child(
                        Switch::new("sw-small")
                            .label(s.opt_small)
                            .checked(self.form.small)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.small = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-verify")
                            .label(s.opt_verify)
                            .checked(self.form.verify)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.verify = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-windowed")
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
                    .gap_6()
                    .flex_wrap()
                    .child(
                        Switch::new("sw-vdata")
                            .label(s.opt_virtual_data)
                            .checked(self.form.virtual_data)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.virtual_data = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-stdlib")
                            .label(s.opt_keep_all_stdlib)
                            .checked(self.form.keep_all_stdlib)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.keep_all_stdlib = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-tix")
                            .label(s.opt_keep_tix)
                            .checked(self.form.keep_tix)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.keep_tix = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-qt")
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
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_hidden_imports,
                        Input::new(&self.inputs.hidden_imports).cleanable(true),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_include_packages,
                        Input::new(&self.inputs.include_packages).cleanable(true),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_exclude_modules,
                        Input::new(&self.inputs.exclude_modules).cleanable(true),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_add_data,
                        Input::new(&self.inputs.add_data).cleanable(true),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_extra_bins,
                        Input::new(&self.inputs.extra_bins).cleanable(true),
                        cx,
                    ))
                    .child(
                        h_flex()
                            .flex_1()
                            .gap_3()
                            .child(Self::render_field(
                                s.lbl_host,
                                Input::new(&self.inputs.host),
                                cx,
                            ))
                            .child(Self::render_field(
                                s.lbl_port,
                                Input::new(&self.inputs.port),
                                cx,
                            ))
                            .child(Self::render_field(
                                s.lbl_workers,
                                Input::new(&self.inputs.workers),
                                cx,
                            )),
                    ),
            )
    }

    fn render_windows_options(
        &self,
        s: &'static Strings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_icon,
                        self.render_browse_input(
                            "browse-icon",
                            &self.inputs.icon,
                            BrowseField::IconFile,
                            s,
                            cx,
                        ),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_splash,
                        self.render_browse_input(
                            "browse-splash",
                            &self.inputs.splash,
                            BrowseField::SplashFile,
                            s,
                            cx,
                        ),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .items_end()
                    .child(
                        div().flex_1().child(
                            Switch::new("sw-uac")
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
                        Select::new(&self.inputs.dpi_aware),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_file_version,
                        Input::new(&self.inputs.file_version).cleanable(true),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_product_version,
                        Input::new(&self.inputs.product_version).cleanable(true),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_product_name,
                        Input::new(&self.inputs.product_name).cleanable(true),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_company_name,
                        Input::new(&self.inputs.company_name).cleanable(true),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_file_description,
                        Input::new(&self.inputs.file_description).cleanable(true),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_legal_copyright,
                        Input::new(&self.inputs.legal_copyright).cleanable(true),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_sign_pfx,
                        self.render_browse_input(
                            "browse-pfx",
                            &self.inputs.sign_pfx,
                            BrowseField::SignPfxFile,
                            s,
                            cx,
                        ),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_sign_thumbprint,
                        Input::new(&self.inputs.sign_thumbprint).cleanable(true),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_sign_timestamp,
                        Input::new(&self.inputs.sign_timestamp).cleanable(true),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_sign_password_env,
                        Input::new(&self.inputs.sign_password_env).cleanable(true),
                        cx,
                    )),
            )
            .child(Self::render_field(
                s.lbl_signtool,
                self.render_browse_input(
                    "browse-signtool",
                    &self.inputs.signtool,
                    BrowseField::SigntoolFile,
                    s,
                    cx,
                ),
                cx,
            ))
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .bg(theme.muted)
                    .text_color(theme.muted_foreground)
                    .text_xs()
                    .child(Icon::new(IconName::Shield).xsmall())
                    .child(s.sign_note),
            )
    }

    fn render_linux_options(
        &self,
        s: &'static Strings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_6()
                    .flex_wrap()
                    .child(
                        Switch::new("sw-targz")
                            .label(s.opt_tar_gz)
                            .checked(self.form.tar_gz)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.tar_gz = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-deb")
                            .label(s.opt_deb)
                            .checked(self.form.deb)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.deb = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-appimage")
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
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_desktop_categories,
                        Input::new(&self.inputs.desktop_categories).cleanable(true),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_desktop_comment,
                        Input::new(&self.inputs.desktop_comment).cleanable(true),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_deb_maintainer,
                        Input::new(&self.inputs.deb_maintainer).cleanable(true),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_deb_depends,
                        Input::new(&self.inputs.deb_depends).cleanable(true),
                        cx,
                    )),
            )
            .child(Self::render_field(
                s.lbl_appimagetool,
                self.render_browse_input(
                    "browse-appimagetool",
                    &self.inputs.appimagetool,
                    BrowseField::AppimagetoolFile,
                    s,
                    cx,
                ),
                cx,
            ))
    }

    fn render_macos_options(
        &self,
        s: &'static Strings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_6()
                    .flex_wrap()
                    .child(
                        Switch::new("sw-macos-bundle")
                            .label(s.opt_macos_bundle)
                            .checked(self.form.macos_bundle)
                            .on_change(cx.listener(|this, v: &bool, _, cx| {
                                this.form.macos_bundle = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("sw-dmg")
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
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_bundle_id,
                        Input::new(&self.inputs.bundle_id).cleanable(true),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_codesign,
                        Input::new(&self.inputs.codesign).cleanable(true),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Self::render_field(
                        s.lbl_entitlements,
                        self.render_browse_input(
                            "browse-entitlements",
                            &self.inputs.entitlements,
                            BrowseField::EntitlementsFile,
                            s,
                            cx,
                        ),
                        cx,
                    ))
                    .child(Self::render_field(
                        s.lbl_notarize_profile,
                        Input::new(&self.inputs.notarize_profile).cleanable(true),
                        cx,
                    )),
            )
    }

    fn render_action_bar(&self, s: &'static Strings, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let running = self.build_status == BuildStatus::Running;
        let status_tag = match self.build_status {
            BuildStatus::Idle => Tag::secondary().rounded_full().child(s.status_idle),
            BuildStatus::Running => Tag::info().rounded_full().child(s.status_building),
            BuildStatus::Success => Tag::success().rounded_full().child(s.status_success),
            BuildStatus::Failed => Tag::danger().rounded_full().child(s.status_failed),
            BuildStatus::Cancelled => Tag::warning().rounded_full().child(s.status_cancelled),
        };
        let has_output = self.last_output.is_some();

        h_flex()
            .flex_shrink_0()
            .min_h(px(54.))
            .px_4()
            .py_2()
            .gap_2p5()
            .items_center()
            .bg(theme.status_bar)
            .border_t_1()
            .border_color(theme.border)
            .child(status_tag)
            .when_some(self.build_elapsed, |el, dur| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format_elapsed(dur)),
                )
            })
            .when_some(self.last_error.clone(), |el, err| {
                el.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(err),
                )
            })
            .when(self.last_error.is_none(), |el| el.child(div().flex_1()))
            .when(has_output, |el| {
                el.child(
                    Button::new("btn-open-output")
                        .outline()
                        .small()
                        .icon(IconName::FolderOpen)
                        .label(s.btn_open_output)
                        .on_click(cx.listener(|this, _, _, cx| this.open_output(cx))),
                )
                .child(
                    Button::new("btn-inspect-output")
                        .outline()
                        .small()
                        .icon(IconName::Search)
                        .label(s.btn_inspect_output)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.inspect_last_output(window, cx);
                        })),
                )
                .child(
                    Button::new("btn-run-output")
                        .outline()
                        .small()
                        .icon(IconName::ExternalLink)
                        .label(s.btn_run_app)
                        .on_click(cx.listener(|this, _, _, cx| this.run_app_output(cx))),
                )
            })
            .child(
                Button::new("btn-toggle-logs")
                    .ghost()
                    .small()
                    .icon(IconName::Terminal)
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
    }

    fn render_log_console(&self, s: &'static Strings, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let copy_label = if self.is_flashed("log") {
            s.btn_copied
        } else {
            s.log_copy
        };

        v_flex()
            .flex_shrink_0()
            .h(px(192.))
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                h_flex()
                    .h(px(34.))
                    .flex_shrink_0()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .bg(theme.muted)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(Icon::new(IconName::Terminal).xsmall())
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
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
                            .icon(IconName::Trash)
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
                            .icon(IconName::X)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_logs = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div().flex_1().min_h_0().overflow_y_scrollbar().child(
                    v_flex()
                        .p_3()
                        .gap_0p5()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .when(self.logs.is_empty(), |el| {
                            el.child(div().text_color(theme.muted_foreground).child(s.log_empty))
                        })
                        .children(self.logs.iter().map(|line| {
                            let color = match line.level {
                                LogLevel::Success => theme.success,
                                LogLevel::Warn => theme.warning,
                                LogLevel::Error => theme.danger,
                                LogLevel::Normal => theme.foreground,
                            };
                            div().text_color(color).child(line.text.clone())
                        })),
                ),
            )
    }

    fn render_config_view(&self, s: &'static Strings, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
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

        div().flex_1().min_h_0().overflow_y_scrollbar().child(
            v_flex()
                .p_5()
                .gap_4()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_lg()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(s.config_title),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(s.config_note),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("cfg-init")
                                        .outline()
                                        .small()
                                        .icon(IconName::Sparkles)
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
                                        .label(s.btn_load_toml)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.load_toml_dialog(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("cfg-save")
                                        .primary()
                                        .small()
                                        .icon(IconName::Save)
                                        .label(s.btn_save_toml)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_toml_dialog(cx);
                                        })),
                                ),
                        ),
                )
                .child(
                    v_flex()
                        .p_4()
                        .gap_3()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(s.config_toml_heading),
                                )
                                .child(
                                    Button::new("cfg-copy-toml")
                                        .secondary()
                                        .small()
                                        .icon(if self.is_flashed("toml") {
                                            IconName::Check
                                        } else {
                                            IconName::Copy
                                        })
                                        .label(copy_toml_label)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.copy_toml(cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .p_3()
                                .rounded_md()
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.background)
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .text_color(theme.foreground)
                                .overflow_x_scrollbar()
                                .child(toml_text),
                        ),
                )
                .child(
                    v_flex()
                        .p_4()
                        .gap_3()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(s.config_cli_heading),
                                )
                                .child(
                                    Button::new("cfg-copy-cli")
                                        .secondary()
                                        .small()
                                        .icon(if self.is_flashed("cli") {
                                            IconName::Check
                                        } else {
                                            IconName::Copy
                                        })
                                        .label(copy_cli_label)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.copy_cli(cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .p_3()
                                .rounded_md()
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.background)
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .text_color(theme.foreground)
                                .overflow_x_scrollbar()
                                .child(cli_text),
                        ),
                ),
        )
    }

    fn render_stat_card(&self, label: &'static str, value: String, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .flex_1()
            .min_w_0()
            .p_3()
            .gap_1()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(label),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .truncate()
                    .child(value),
            )
    }

    fn render_inspect_view(&self, s: &'static Strings, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let filter = self
            .inspect_filter_input
            .read(cx)
            .value()
            .to_ascii_lowercase();

        div().flex_1().min_h_0().overflow_y_scrollbar().child(
            v_flex()
                .p_5()
                .gap_4()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(s.inspect_title),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Input::new(&self.inspect_path_input)
                                .cleanable(true)
                                .flex_1(),
                        )
                        .child(
                            Button::new("inspect-browse")
                                .outline()
                                .label(s.btn_browse)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.browse_field_in(BrowseField::InspectPath, window, cx);
                                })),
                        )
                        .child(
                            Button::new("inspect-run")
                                .primary()
                                .loading(self.inspect_loading)
                                .icon(IconName::Search)
                                .label(s.btn_inspect)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_inspect_from_input(cx);
                                })),
                        ),
                )
                .when_some(self.inspect_error.clone(), |el, err| {
                    el.child(
                        div()
                            .p_3()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.danger)
                            .text_xs()
                            .text_color(theme.danger)
                            .child(err),
                    )
                })
                .map(|el| match &self.inspect_report {
                    None => el.child(
                        v_flex()
                            .p_8()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.popover)
                            .text_color(theme.muted_foreground)
                            .child(Icon::new(IconName::Box))
                            .child(div().text_sm().child(s.inspect_empty)),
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
                        let shown = matched
                            .into_iter()
                            .take(MAX_INSPECT_ROWS)
                            .collect::<Vec<_>>();

                        el.child(
                            h_flex()
                                .gap_3()
                                .child(self.render_stat_card(
                                    s.inspect_summary_app,
                                    format!("{} ({})", report.app_name, report.mode),
                                    cx,
                                ))
                                .child(self.render_stat_card(
                                    s.inspect_summary_target,
                                    report.target.clone(),
                                    cx,
                                ))
                                .child(self.render_stat_card(
                                    s.inspect_summary_python,
                                    report.python_version.clone(),
                                    cx,
                                ))
                                .child(self.render_stat_card(
                                    s.inspect_summary_entries,
                                    report.entries_total.to_string(),
                                    cx,
                                ))
                                .child(self.render_stat_card(
                                    s.inspect_summary_stub,
                                    format_bytes(report.stub_offset),
                                    cx,
                                )),
                        )
                        .child(
                            self.render_card(s.inspect_groups_title, cx)
                                .child(
                                    h_flex()
                                        .px_2()
                                        .pb_1()
                                        .border_b_1()
                                        .border_color(theme.border)
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted_foreground)
                                        .child(div().w(px(110.)).child(s.inspect_col_kind))
                                        .child(div().w(px(72.)).child(s.inspect_col_count))
                                        .child(div().w(px(110.)).child(s.inspect_col_raw))
                                        .child(div().w(px(110.)).child(s.inspect_col_packed))
                                        .child(div().flex_1().child(s.inspect_col_ratio)),
                                )
                                .children(report.groups.iter().map(|g| {
                                    let pct = g.ratio.clamp(0.0, 100.0) as f32;
                                    h_flex()
                                        .px_2()
                                        .py_1p5()
                                        .items_center()
                                        .text_xs()
                                        .child(
                                            div()
                                                .w(px(110.))
                                                .child(Tag::secondary().child(g.kind.clone())),
                                        )
                                        .child(
                                            div()
                                                .w(px(72.))
                                                .text_color(theme.foreground)
                                                .child(g.count.to_string()),
                                        )
                                        .child(
                                            div()
                                                .w(px(110.))
                                                .text_color(theme.muted_foreground)
                                                .child(format_bytes(g.raw_bytes)),
                                        )
                                        .child(
                                            div()
                                                .w(px(110.))
                                                .text_color(theme.foreground)
                                                .child(format_bytes(g.packed_bytes)),
                                        )
                                        .child(
                                            h_flex()
                                                .flex_1()
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .h(px(6.))
                                                        .rounded_full()
                                                        .bg(theme.muted)
                                                        .child(
                                                            div()
                                                                .h(px(6.))
                                                                .rounded_full()
                                                                .bg(theme.primary)
                                                                .w(relative(pct / 100.0)),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .w(px(48.))
                                                        .text_color(theme.muted_foreground)
                                                        .child(format!("{:.1}%", g.ratio)),
                                                ),
                                        )
                                })),
                        )
                        .child(
                            self.render_card(s.inspect_entries_title, cx)
                                .child(
                                    h_flex()
                                        .gap_3()
                                        .items_center()
                                        .child(
                                            Input::new(&self.inspect_filter_input)
                                                .cleanable(true)
                                                .flex_1(),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(format!(
                                                    "{} {} / {}",
                                                    s.inspect_showing_prefix,
                                                    shown.len(),
                                                    total_matched
                                                )),
                                        ),
                                )
                                .children(shown.into_iter().map(|e| {
                                    h_flex()
                                        .px_2()
                                        .py_1()
                                        .gap_2()
                                        .items_center()
                                        .border_b_1()
                                        .border_color(theme.border)
                                        .text_xs()
                                        .child(
                                            div()
                                                .w(px(80.))
                                                .child(Tag::secondary().child(e.kind.clone())),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_color(theme.foreground)
                                                .child(e.path.clone()),
                                        )
                                        .child(
                                            div()
                                                .w(px(82.))
                                                .text_color(theme.muted_foreground)
                                                .child(format_bytes(e.raw_bytes)),
                                        )
                                        .child(
                                            div()
                                                .w(px(82.))
                                                .text_color(theme.foreground)
                                                .child(format_bytes(e.packed_bytes)),
                                        )
                                })),
                        )
                    }
                }),
        )
    }

    fn render_doctor_view(&self, s: &'static Strings, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();

        div().flex_1().min_h_0().overflow_y_scrollbar().child(
            v_flex()
                .p_5()
                .gap_4()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(s.doctor_title),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(240.))
                                        .child(Select::new(&self.doctor_target_select)),
                                )
                                .child(
                                    Button::new("doctor-refresh")
                                        .primary()
                                        .loading(self.doctor_loading)
                                        .disabled(self.doctor_loading)
                                        .icon(IconName::RefreshCw)
                                        .label(s.btn_refresh)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.run_doctor_async(cx);
                                        })),
                                ),
                        ),
                )
                .when_some(self.doctor_error.clone(), |el, err| {
                    el.child(
                        div()
                            .p_3()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.danger)
                            .text_xs()
                            .text_color(theme.danger)
                            .child(err),
                    )
                })
                .map(|el| match (&self.doctor_report, self.doctor_loading) {
                    (None, true) => el.child(
                        div()
                            .p_6()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.popover)
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(s.doctor_running),
                    ),
                    (None, false) => el.child(
                        div()
                            .p_6()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.popover)
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(s.doctor_empty),
                    ),
                    (Some(report), _) => el
                        .child(
                            h_flex()
                                .gap_2()
                                .flex_wrap()
                                .items_center()
                                .child(
                                    Tag::success()
                                        .rounded_full()
                                        .child(format!("{} {}", s.doctor_ok, report.summary.ok)),
                                )
                                .child(
                                    Tag::warning().rounded_full().child(format!(
                                        "{} {}",
                                        s.doctor_warn, report.summary.warn
                                    )),
                                )
                                .child(
                                    Tag::info().rounded_full().child(format!(
                                        "{} {}",
                                        s.doctor_info, report.summary.info
                                    )),
                                )
                                .child(
                                    Tag::danger().rounded_full().child(format!(
                                        "{} {}",
                                        s.doctor_miss, report.summary.miss
                                    )),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_3()
                                .child(self.render_stat_card(
                                    s.doctor_cache_label,
                                    report.cache_dir.clone(),
                                    cx,
                                ))
                                .child(self.render_stat_card(
                                    s.doctor_runtimes_label,
                                    report.cached_runtimes.len().to_string(),
                                    cx,
                                ))
                                .child(self.render_stat_card(
                                    s.doctor_stubs_label,
                                    report.cached_stubs.len().to_string(),
                                    cx,
                                )),
                        )
                        .child(v_flex().gap_2().children(report.checks.iter().map(|chk| {
                            let status_tag = match chk.status.as_str() {
                                "ok" => Tag::success().rounded_full().child(s.doctor_ok),
                                "warn" => Tag::warning().rounded_full().child(s.doctor_warn),
                                "miss" => Tag::danger().rounded_full().child(s.doctor_miss),
                                _ => Tag::info().rounded_full().child(s.doctor_info),
                            };
                            h_flex()
                                .p_3()
                                .gap_3()
                                .items_center()
                                .rounded_lg()
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.popover)
                                .child(div().w(px(62.)).child(status_tag))
                                .child(
                                    div()
                                        .w(px(80.))
                                        .child(Tag::secondary().child(chk.category.clone())),
                                )
                                .child(
                                    div()
                                        .w(px(140.))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(chk.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(chk.detail.clone()),
                                )
                        }))),
                }),
        )
    }
}

impl Render for OnepackApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.lang.t();
        let (bg, fg) = {
            let theme = cx.theme();
            (theme.background, theme.foreground)
        };
        let body = match self.nav {
            NavView::Build => self.render_build_view(s, cx).into_any_element(),
            NavView::Config => self.render_config_view(s, cx).into_any_element(),
            NavView::Inspect => self.render_inspect_view(s, cx).into_any_element(),
            NavView::Doctor => self.render_doctor_view(s, cx).into_any_element(),
        };

        v_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .child(self.render_top_bar(s, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_sidebar(s, cx))
                    .child(v_flex().flex_1().min_w_0().min_h_0().child(body)),
            )
    }
}
