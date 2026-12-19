//! The native Scene runner. Native lifecycle calls run on GPUI's foreground
//! executor, outside entity borrows, so COM/plugin callbacks may re-enter GPUI.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::{
    App, AppContext as _, Context, Div, ElementId, Entity, InteractiveElement, IntoElement,
    ParentElement, PathPromptOptions, Render, ScrollHandle, SharedString, Styled, Subscription,
    TitlebarOptions, Window, WindowBounds, WindowControlArea, WindowOptions, div, px, relative, rgb, size,
};
use gpui_deck::{
    Button, Root, ScrollArea, SelectItem, SelectState, Slider, SliderEvent, SliderState, SliderThumb, StyledExt as _, Switch,
};
use mixlive_audio_windows::control::{GainTarget, LiveCommand, MuteTarget, RouteMix, RouteSource};
use mixlive_audio_windows::config::{AppSource, AuxSource, MicSource, OutputBinding, PitchConfig, MAX_APPS, bound_mixes};
use mixlive_audio_windows::devices::{AppInfo, DeviceInfo};
use mixlive_audio_windows::plugin::{ChainEdit, EffectSpec, LiveParameter};
use mixlive_audio_windows::windows::{device_catalog, list_apps};
use mixlive_effects::{VocalParameter, VocalSettings};

use crate::{
    aux_editor::{AuxEditor, AuxEvent},
    form::{FormEvent, SceneForm, select_control, selected},
    mic_editor::{MicEditor, MicEvent},
    output_editor::{OutputEditor, OutputEvent},
    parameter_editor::{ParameterEditor, ParameterEvent},
    pitch_editor::{PitchEditor, PitchEvent},
    presets::{HomeValues, Preset, Presets},
    session::Session,
    vocal_editor::{VocalEditor, VocalEvent},
};

mod home;
use home::Home;

pub(crate) const BACKGROUND: u32 = 0x000000;
pub(crate) const SURFACE: u32 = 0x1c1c1e;
pub(crate) const RAISED: u32 = 0x2c2c2e;
pub(crate) const BORDER: u32 = 0x3a3a3c;
pub(crate) const TEXT: u32 = 0xffffff;
pub(crate) const MUTED: u32 = 0x98989f;
pub(crate) const ACCENT: u32 = 0x0a84ff;
pub(crate) const DANGER: u32 = 0xff453a;
const GREEN: u32 = 0x30d158;
const ORANGE: u32 = 0xff9f0a;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FaderTarget {
    Gain(GainTarget),
    Route(RouteSource, RouteMix),
    Trim(RouteSource),
    Vocal(VocalParameter),
}

impl FaderTarget {
    fn command(self, value: f32) -> LiveCommand {
        match self {
            Self::Gain(target) => LiveCommand::Gain { target, db: value },
            Self::Route(source, mix) => LiveCommand::RouteGain { source, mix, db: value },
            Self::Trim(source) => LiveCommand::SourceTrim { source, db: value },
            Self::Vocal(parameter) => LiveCommand::Vocal { parameter, value },
        }
    }

    fn range(self) -> std::ops::RangeInclusive<f32> {
        match self {
            Self::Vocal(parameter) => parameter.range(),
            _ => -96.0..=0.0,
        }
    }

    fn step(self) -> f32 {
        match self {
            Self::Vocal(VocalParameter::Strength | VocalParameter::ReverbMix | VocalParameter::EchoMix | VocalParameter::EchoFeedback) => 0.01,
            Self::Vocal(VocalParameter::EqHpf) => 1.0,
            _ => 0.1,
        }
    }

    fn value_label(self, value: f32) -> String {
        match self {
            Self::Vocal(VocalParameter::Strength | VocalParameter::ReverbMix | VocalParameter::EchoMix | VocalParameter::EchoFeedback) => format!("{:.1}%", value * 100.0),
            Self::Vocal(VocalParameter::ReverbDecay) => format!("{value:.2} s"),
            Self::Vocal(VocalParameter::CompressorRatio) => format!("{value:.1}:1"),
            Self::Vocal(VocalParameter::CompressorAttack | VocalParameter::CompressorRelease) => format!("{value:.1} ms"),
            Self::Vocal(VocalParameter::Compressor | VocalParameter::Deesser) => format!("{value:.1} dBFS"),
            Self::Vocal(VocalParameter::EqHpf) => format!("{value:.0} Hz"),
            Self::Vocal(VocalParameter::EqBody | VocalParameter::EqPresence | VocalParameter::EqAir) => format!("{value:+.1} dB"),
            _ => format!("{value:.1} dB"),
        }
    }
}

struct Fader {
    target: FaderTarget,
    state: Entity<SliderState>,
}

struct InstalledPlugins {
    paths: Vec<PathBuf>,
    picker: Entity<SelectState>,
    _subscription: Subscription,
}

struct AvailableApps {
    catalog: Vec<AppInfo>,
    picker: Entity<SelectState>,
    channels: Entity<SelectState>,
    _subscriptions: Vec<Subscription>,
}

enum Operation {
    Devices,
    EditDevices,
    Start,
    Stop,
    OpenPreset { scene: Option<PathBuf>, values: Option<HomeValues>, start: bool },
    StopAndSave(PathBuf),
    Editor { index: usize, open: bool },
    Parameters { index: usize },
    SetParameter { index: usize, id: u32, normalized: f64 },
    EditChain(ChainEdit),
    SetPitch(PitchConfig),
    SetVocalSettings(VocalSettings),
    RefreshApps,
    AddApp(AppSource),
    RemoveApp(usize),
    MicDevices,
    SetMic(MicSource),
    AuxDevices,
    SetAux(Option<AuxSource>),
    OutputDevices,
    SetOutputs(Vec<OutputBinding>),
    Close,
}

pub struct MixLive {
    session: Session,
    home: Home,
    font: &'static str,
    busy: Option<&'static str>,
    picking: bool,
    details: bool,
    selected_name: String,
    faders: Vec<Fader>,
    subscriptions: Vec<Subscription>,
    form: Option<Entity<SceneForm>>,
    form_subscription: Option<Subscription>,
    parameter_editor: Option<Entity<ParameterEditor>>,
    parameter_subscription: Option<Subscription>,
    pitch_editor: Option<Entity<PitchEditor>>,
    pitch_subscription: Option<Subscription>,
    vocal_editor: Option<Entity<VocalEditor>>,
    vocal_subscription: Option<Subscription>,
    mic_editor: Option<Entity<MicEditor>>,
    mic_subscription: Option<Subscription>,
    aux_editor: Option<Entity<AuxEditor>>,
    aux_subscription: Option<Subscription>,
    output_editor: Option<Entity<OutputEditor>>,
    output_subscription: Option<Subscription>,
    installed_plugins: Option<InstalledPlugins>,
    available_apps: Option<AvailableApps>,
    scanning_plugins: bool,
    workspace_scroll: ScrollHandle,
}

impl MixLive {
    fn new(scene: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut session = Session::default();
        let home = Home::load(scene, &mut session);
        let selected_name = scene_name(&session);

        let owner = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            owner
                .update(cx, |this, cx| {
                    if this.busy.is_some() {
                        return false;
                    }
                    this.home.follow(&mut this.session);
                    if let Err(error) = this.home.save(true) {
                        // Nothing more can be shown after closing; keep the window once to say so.
                        this.home_save_failed(error);
                        cx.notify();
                        return false;
                    }
                    if this.session.running() {
                        this.perform(Operation::Close, window, cx);
                        false
                    } else {
                        true
                    }
                })
                .unwrap_or(true)
        });

        // Poll on the loading/foreground thread, but release App and entity borrows
        // before native editor resize/detach can synchronously dispatch window messages.
        cx.spawn_in(window, async move |owner, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let taken = cx.update(|_, cx| {
                    owner.update(cx, |this, cx| {
                        if this.busy.is_some() {
                            return None;
                        }
                        this.home.follow(&mut this.session);
                        if let Err(error) = this.home.save(false) {
                            this.home_save_failed(error);
                            cx.notify();
                        }
                        if !this.session.running() {
                            return None;
                        }
                        this.busy = Some("플러그인 상태 확인 중");
                        Some(std::mem::take(&mut this.session))
                    })
                });
                let mut session = match taken {
                    Ok(Ok(Some(session))) => session,
                    Ok(Ok(None)) => continue,
                    _ => break,
                };
                let result = session.poll();
                let alive = cx.update(|window, cx| {
                    owner.update(cx, |this, cx| {
                        this.session = session;
                        this.busy = None;
                        match result {
                            Err(_) => this.perform(Operation::Stop, window, cx),
                            Ok(changed) => {
                                if changed {
                                    this.home.meter(this.session.levels.map(|levels| levels.mic_input));
                                    cx.notify();
                                }
                            }
                        }
                    }).is_ok()
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        })
        .detach();

        let mut this = Self {
            session,
            home,
            font: if cx.text_system().all_font_names().iter().any(|name| name == "Pretendard") { "Pretendard" } else { "Malgun Gothic" },
            busy: None,
            picking: false,
            details: false,
            selected_name,
            faders: Vec::new(),
            subscriptions: Vec::new(),
            form: None,
            form_subscription: None,
            parameter_editor: None,
            parameter_subscription: None,
            pitch_editor: None,
            pitch_subscription: None,
            vocal_editor: None,
            vocal_subscription: None,
            mic_editor: None,
            mic_subscription: None,
            aux_editor: None,
            aux_subscription: None,
            output_editor: None,
            output_subscription: None,
            installed_plugins: None,
            available_apps: None,
            scanning_plugins: false,
            workspace_scroll: ScrollHandle::new(),
        };
        this.install_home_slider(cx);
        this
    }

    fn home_save_failed(&mut self, error: String) {
        self.session.message = "첫 화면 설정을 저장하지 못했습니다.".into();
        self.session.error = Some(error);
    }

    fn choose_scene(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.picking || self.session.running() || self.form.is_some() {
            return;
        }
        self.picking = true;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("MixLive Scene 열기".into()),
        });
        cx.notify();
        cx.spawn_in(window, async move |owner, cx| {
            let result = paths.await;
            let _ = cx.update(move |_, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.picking = false;
                    match result {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next() {
                                this.parameter_editor = None;
                                this.parameter_subscription = None;
                                this.pitch_editor = None;
                                this.pitch_subscription = None;
                                this.vocal_editor = None;
                                this.vocal_subscription = None;
                                let _ = this.session.open(path);
                                this.selected_name = scene_name(&this.session);
                                this.workspace_scroll.set_offset(Default::default());
                            }
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(error)) => this.session.error = Some(error.to_string()),
                        Err(error) => this.session.error = Some(error.to_string()),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn install_form(&mut self, form: Entity<SceneForm>, window: &Window, cx: &mut Context<Self>) {
        self.parameter_editor = None;
        self.parameter_subscription = None;
        self.pitch_editor = None;
        self.pitch_subscription = None;
        self.vocal_editor = None;
        self.vocal_subscription = None;
        self.form_subscription =
            Some(
                cx.subscribe_in(&form, window, |this, form, event, window, cx| match event {
                    FormEvent::Save => this.save_scene(window, cx),
                    FormEvent::Cancel if !this.picking && !form.read(cx).is_busy(cx) => {
                        this.form = None;
                        this.form_subscription = None;
                        this.workspace_scroll.set_offset(Default::default());
                        cx.notify();
                    }
                    FormEvent::Cancel => {}
                }),
            );
        self.form = Some(form);
        self.workspace_scroll.set_offset(Default::default());
        cx.notify();
    }

    fn edit_sound(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.picking || self.session.running() || self.form.is_some() {
            return;
        }
        let Some(scene) = self.session.scene() else {
            return;
        };
        let form = cx.new(|cx| SceneForm::edit(scene, window, cx));
        self.session.error = None;
        self.install_form(form, window, cx);
    }

    fn save_scene(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking || self.busy.is_some() || self.session.running() {
            return;
        }
        let Some(form) = self.form.clone() else {
            return;
        };
        let scene = match form.read(cx).build_scene(cx) {
            Ok(scene) => scene,
            Err(error) => {
                form.update(cx, |form, cx| form.show_error(Some(error), cx));
                return;
            }
        };
        let directory = self
            .session
            .path()
            .and_then(|path| path.parent())
            .filter(|path| !path.as_os_str().is_empty())
            .map(PathBuf::from)
            .map(Ok)
            .unwrap_or_else(std::env::current_dir);
        let directory = match directory {
            Ok(directory) => directory,
            Err(error) => {
                form.update(cx, |form, cx| form.show_error(Some(error.to_string()), cx));
                return;
            }
        };
        self.picking = true;
        form.update(cx, |form, cx| {
            form.show_error(None, cx);
            form.set_busy(true, window, cx);
        });
        let path = cx.prompt_for_new_path(&directory, Some("새 Scene.mixlive-scene.json"));
        cx.notify();
        cx.spawn_in(window, async move |owner, cx| {
            let result = path.await;
            let _ = cx.update(move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.picking = false;
                    form.update(cx, |form, cx| form.set_busy(false, window, cx));
                    let error = match result {
                        Ok(Ok(Some(path))) => match this.session.save_new(path, scene) {
                            Ok(()) => {
                                this.selected_name = scene_name(&this.session);
                                this.form = None;
                                this.form_subscription = None;
                                this.workspace_scroll.set_offset(Default::default());
                                this.home.follow(&mut this.session);
                                if this.home.setting_up { this.show_home(window, cx); }
                                None
                            }
                            Err(error) => Some(format!("새 파일로 저장하지 못했습니다: {error}")),
                        },
                        Ok(Ok(None)) => None,
                        Ok(Err(error)) => Some(error.to_string()),
                        Err(error) => Some(error.to_string()),
                    };
                    if let Some(error) = error {
                        form.update(cx, |form, cx| form.show_error(Some(error), cx));
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn choose_snapshot_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking || self.busy.is_some() || !self.session.running() {
            return;
        }
        let directory = self.session.path()
            .and_then(|path| path.parent())
            .filter(|path| !path.as_os_str().is_empty())
            .map(PathBuf::from)
            .map(Ok)
            .unwrap_or_else(std::env::current_dir);
        let directory = match directory {
            Ok(directory) => directory,
            Err(error) => {
                self.session.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        self.picking = true;
        let path = cx.prompt_for_new_path(&directory, Some("실행 상태.mixlive-scene.json"));
        cx.notify();
        cx.spawn_in(window, async move |owner, cx| {
            let result = path.await;
            let _ = cx.update(move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.picking = false;
                    match result {
                        Ok(Ok(Some(path))) if this.session.running() && this.busy.is_none() => {
                            this.perform(Operation::StopAndSave(path), window, cx);
                        }
                        Ok(Ok(_)) => {}
                        Ok(Err(error)) => this.session.error = Some(error.to_string()),
                        Err(error) => this.session.error = Some(error.to_string()),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn choose_effect(&mut self, bundle: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.picking || self.scanning_plugins || !self.session.running() {
            return;
        }
        self.picking = true;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: !bundle,
            directories: bundle,
            multiple: false,
            prompt: Some(if bundle { "실행 중 VST3 폴더 추가" } else { "실행 중 VST3 파일 추가" }.into()),
        });
        cx.notify();
        cx.spawn_in(window, async move |owner, cx| {
            let result = paths.await;
            let _ = cx.update(move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.picking = false;
                    match result {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next() {
                                this.add_effect(path, window, cx);
                            }
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(error)) => this.session.error = Some(error.to_string()),
                        Err(error) => this.session.error = Some(error.to_string()),
                    }
                    cx.notify();
                });
            });
        }).detach();
    }

    fn add_effect(&mut self, plugin: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.perform(Operation::EditChain(ChainEdit::Add(EffectSpec {
            plugin, class_id: None, state: None, bypassed: false,
        })), window, cx);
    }

    /// Reuse the CLI's filesystem-only candidate search. Native loading is an explicit add.
    fn scan_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.picking || self.scanning_plugins || !self.session.running() {
            return;
        }
        self.scanning_plugins = true;
        self.installed_plugins = None;
        self.session.error = None;
        let scan = cx.background_executor().spawn(async {
            mixlive_vst3::host::list(&[]).map_err(|error| error.to_string())
        });
        cx.notify();
        cx.spawn_in(window, async move |owner, cx| {
            let result = scan.await;
            let _ = cx.update(move |_, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.scanning_plugins = false;
                    match result {
                        Ok(paths) => {
                            let items = std::iter::once(SelectItem::new("", "추가할 VST3 선택"))
                                .chain(paths.iter().enumerate().map(|(index, path)| {
                                    SelectItem::new(index.to_string(), path.to_string_lossy().into_owned())
                                })).collect::<Vec<_>>();
                            let picker = cx.new(|cx| SelectState::new(items, cx).default_value(""));
                            let subscription = cx.observe(&picker, |_, _, cx| cx.notify());
                            this.installed_plugins = Some(InstalledPlugins { paths, picker, _subscription: subscription });
                        }
                        Err(error) => this.session.error = Some(error),
                    }
                    cx.notify();
                });
            });
        }).detach();
    }

    fn add_installed_effect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(installed) = &self.installed_plugins else { return; };
        let Some(index) = selected(&installed.picker, cx).and_then(|value| value.parse::<usize>().ok()) else { return; };
        let Some(path) = installed.paths.get(index).cloned() else { return; };
        self.add_effect(path, window, cx);
    }

    fn install_app_picker(&mut self, catalog: Vec<AppInfo>, cx: &mut Context<Self>) {
        let items = std::iter::once(SelectItem::new("", "추가할 앱 선택"))
            .chain(catalog.iter().map(|app| {
                let label = match &app.target {
                    Ok(target) => format!("{} · PID {}", app.path, target.pid),
                    Err(error) => format!("{} · {error}", app.path),
                };
                SelectItem::new(app.path.clone(), label).disabled(app.target.is_err())
            })).collect::<Vec<_>>();
        let picker = cx.new(|cx| SelectState::new(items, cx).default_value(""));
        let channels = cx.new(|cx| SelectState::new([
            SelectItem::new("1,2", "1, 2 · 스테레오"),
            SelectItem::new("1", "1 · 모노"),
            SelectItem::new("2", "2 · 모노"),
            SelectItem::new("2,1", "2, 1 · 좌우 교환"),
        ], cx).default_value("1,2"));
        let subscriptions = vec![
            cx.observe(&picker, |_, _, cx| cx.notify()),
            cx.observe(&channels, |_, _, cx| cx.notify()),
        ];
        self.available_apps = Some(AvailableApps { catalog, picker, channels, _subscriptions: subscriptions });
    }

    fn selected_app(&self, cx: &App) -> Option<AppSource> {
        let available = self.available_apps.as_ref()?;
        let path = selected(&available.picker, cx)?;
        let current = self.session.apps();
        if current.len() >= MAX_APPS || current.iter().any(|app| app.path.eq_ignore_ascii_case(&path))
            || !available.catalog.iter().any(|app| app.path == path && app.target.is_ok()) {
            return None;
        }
        let mut source = AppSource::new(path);
        source.channels = crate::draft::channels(&selected(&available.channels, cx)?).ok()?;
        Some(source)
    }

    fn add_selected_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(source) = self.selected_app(cx) {
            self.perform(Operation::AddApp(source), window, cx);
        }
    }

    fn install_parameters(&mut self, index: usize, parameters: Vec<LiveParameter>, window: &mut Window, cx: &mut Context<Self>) {
        let already_open = self.parameter_editor.as_ref().is_some_and(|editor| editor.read(cx).index == index);
        let selected = self.parameter_editor.as_ref().filter(|editor| editor.read(cx).index == index)
            .and_then(|editor| editor.read(cx).selected_id(cx));
        let editor = cx.new(|cx| ParameterEditor::new(index, parameters, selected, window, cx));
        self.parameter_subscription = Some(cx.subscribe_in(&editor, window, move |this, _, event, window, cx| {
            match event {
                ParameterEvent::Refresh => this.perform(Operation::Parameters { index }, window, cx),
                ParameterEvent::Apply { id, normalized } => this.perform(Operation::SetParameter { index, id: *id, normalized: *normalized }, window, cx),
                ParameterEvent::Close if this.busy.is_none() => {
                    this.parameter_editor = None;
                    this.parameter_subscription = None;
                    cx.notify();
                }
                ParameterEvent::Close => {}
            }
        }));
        self.parameter_editor = Some(editor);
        if !already_open { self.workspace_scroll.set_offset(Default::default()); }
    }

    fn install_pitch_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = self.session.pitch_config() else { return; };
        let editor = cx.new(|cx| PitchEditor::new(config, window, cx));
        self.pitch_subscription = Some(cx.subscribe_in(&editor, window, |this, _, event, window, cx| {
            match event {
                PitchEvent::Apply(config) => this.perform(Operation::SetPitch(*config), window, cx),
                PitchEvent::Reset if this.busy.is_none() && !this.picking && this.session.running() => {
                    this.install_pitch_editor(window, cx);
                    cx.notify();
                }
                PitchEvent::Reset => {}
                PitchEvent::Close if this.busy.is_none() => {
                    this.pitch_editor = None;
                    this.pitch_subscription = None;
                    cx.notify();
                }
                PitchEvent::Close => {}
            }
        }));
        self.pitch_editor = Some(editor);
    }

    fn open_pitch_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.picking || !self.session.running() { return; }
        if self.pitch_editor.is_none() { self.install_pitch_editor(window, cx); }
        self.workspace_scroll.set_offset(Default::default());
        cx.notify();
    }

    fn install_vocal_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = self.session.vocal_settings() else { return; };
        let editor = cx.new(|cx| VocalEditor::new(settings, window, cx));
        self.vocal_subscription = Some(cx.subscribe_in(&editor, window, |this, _, event, window, cx| {
            match event {
                VocalEvent::Apply(settings) => this.perform(Operation::SetVocalSettings(*settings), window, cx),
                VocalEvent::Reset if this.busy.is_none() && !this.picking && this.session.running() => {
                    this.install_vocal_editor(window, cx);
                    cx.notify();
                }
                VocalEvent::Reset => {}
                VocalEvent::Close if this.busy.is_none() => {
                    this.vocal_editor = None;
                    this.vocal_subscription = None;
                    cx.notify();
                }
                VocalEvent::Close => {}
            }
        }));
        self.vocal_editor = Some(editor);
    }

    fn open_vocal_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.picking || !self.session.running() { return; }
        if self.vocal_editor.is_none() { self.install_vocal_editor(window, cx); }
        self.workspace_scroll.set_offset(Default::default());
        cx.notify();
    }

    fn install_mic_editor(&mut self, devices: Vec<DeviceInfo>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.session.microphone() else { return; };
        let aux = self.session.aux_source();
        if let Some(editor) = &self.mic_editor {
            editor.update(cx, |editor, cx| {
                editor.set_devices(devices, window, cx);
                editor.set_current(current, aux, cx);
            });
            return;
        }
        let editor = cx.new(|cx| MicEditor::new(current, aux, devices, window, cx));
        self.mic_subscription = Some(cx.subscribe_in(&editor, window, |this, _, event, window, cx| {
            match event {
                MicEvent::Apply(source) => this.perform(Operation::SetMic(source.clone()), window, cx),
                MicEvent::Refresh => this.perform(Operation::MicDevices, window, cx),
                MicEvent::Close if this.busy.is_none() => {
                    this.mic_editor = None;
                    this.mic_subscription = None;
                    cx.notify();
                }
                MicEvent::Close => {}
            }
        }));
        self.mic_editor = Some(editor);
        self.workspace_scroll.set_offset(Default::default());
    }

    fn install_aux_editor(&mut self, devices: Vec<DeviceInfo>, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.session.aux_source();
        let Some(microphone) = self.session.microphone() else { return; };
        if let Some(editor) = &self.aux_editor {
            editor.update(cx, |editor, cx| {
                editor.set_devices(devices, window, cx);
                editor.set_current(current, (&microphone.input, microphone.channel), cx);
            });
            return;
        }
        let editor = cx.new(|cx| AuxEditor::new(current, (&microphone.input, microphone.channel), devices, window, cx));
        self.aux_subscription = Some(cx.subscribe_in(&editor, window, |this, _, event, window, cx| {
            match event {
                AuxEvent::Apply(source) => this.perform(Operation::SetAux(Some(source.clone())), window, cx),
                AuxEvent::Remove => this.perform(Operation::SetAux(None), window, cx),
                AuxEvent::Refresh => this.perform(Operation::AuxDevices, window, cx),
                AuxEvent::Close if this.busy.is_none() => {
                    this.aux_editor = None;
                    this.aux_subscription = None;
                    cx.notify();
                }
                AuxEvent::Close => {}
            }
        }));
        self.aux_editor = Some(editor);
        self.workspace_scroll.set_offset(Default::default());
    }

    fn install_output_editor(&mut self, devices: Vec<DeviceInfo>, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.session.output_bindings();
        if let Some(editor) = &self.output_editor {
            editor.update(cx, |editor, cx| {
                editor.set_devices(devices, window, cx);
                editor.set_current(current, cx);
            });
            return;
        }
        let editor = cx.new(|cx| OutputEditor::new(current, devices, window, cx));
        self.output_subscription = Some(cx.subscribe_in(&editor, window, |this, _, event, window, cx| {
            match event {
                OutputEvent::Apply(bindings) => this.perform(Operation::SetOutputs(bindings.clone()), window, cx),
                OutputEvent::Refresh => this.perform(Operation::OutputDevices, window, cx),
                OutputEvent::Close if this.busy.is_none() => {
                    this.output_editor = None;
                    this.output_subscription = None;
                    cx.notify();
                }
                OutputEvent::Close => {}
            }
        }));
        self.output_editor = Some(editor);
        self.workspace_scroll.set_offset(Default::default());
    }

    fn open_output_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.picking || !self.session.running() { return; }
        if self.output_editor.is_none() {
            self.perform(Operation::OutputDevices, window, cx);
        } else {
            self.workspace_scroll.set_offset(Default::default());
            cx.notify();
        }
    }

    fn perform(&mut self, operation: Operation, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if matches!(
            operation,
            Operation::Start | Operation::Devices | Operation::EditDevices
        ) && (self.picking || self.form.is_some() || self.session.running())
        {
            return;
        }
        if matches!(operation, Operation::Start | Operation::EditDevices)
            && self.session.scene().is_none()
        {
            return;
        }
        let live_operation = matches!(operation, Operation::Editor { .. } | Operation::Parameters { .. } | Operation::SetParameter { .. } | Operation::EditChain(_) | Operation::SetPitch(_) | Operation::SetVocalSettings(_) | Operation::RefreshApps | Operation::AddApp(_) | Operation::RemoveApp(_) | Operation::MicDevices | Operation::SetMic(_) | Operation::AuxDevices | Operation::SetAux(_) | Operation::OutputDevices | Operation::SetOutputs(_));
        if live_operation && (!self.session.running() || self.picking) {
            return;
        }
        self.home.follow(&mut self.session);
        self.busy = Some(match &operation {
            Operation::OpenPreset { start: true, .. } => "바꾸는 중",
            Operation::OpenPreset { .. } => "여는 중",
            Operation::Devices | Operation::EditDevices => "장치 조회 중",
            Operation::Start => "켜는 중",
            Operation::Stop | Operation::Close => "끄는 중",
            Operation::StopAndSave(_) => "정지 및 저장 중",
            Operation::Editor { .. } => "VST3 원본 창 변경 중",
            Operation::Parameters { .. } => "VST3 파라미터 조회 중",
            Operation::SetParameter { .. } => "VST3 파라미터 적용 중",
            Operation::EditChain(_) => "VST3 체인 변경 중",
            Operation::SetPitch(_) => "음정 설정 적용 중",
            Operation::SetVocalSettings(_) => "보컬 설정 적용 중",
            Operation::RefreshApps => "앱 목록 조회 중",
            Operation::AddApp(_) => "앱 추가 중",
            Operation::RemoveApp(_) => "앱 삭제 중",
            Operation::MicDevices => "마이크 장치 조회 중",
            Operation::SetMic(_) => "마이크 변경 중",
            Operation::AuxDevices => "AUX 장치 조회 중",
            Operation::SetAux(_) => "AUX 변경 중",
            Operation::OutputDevices => "출력 장치 조회 중",
            Operation::SetOutputs(_) => "출력 변경 중",
        });
        if matches!(operation, Operation::EditChain(_)) {
            // Parameter events capture a slot index. A topology change invalidates that selection.
            self.parameter_editor = None;
            self.parameter_subscription = None;
        }
        if !live_operation {
            self.faders.clear();
            self.subscriptions.clear();
            self.parameter_editor = None;
            self.parameter_subscription = None;
            self.pitch_editor = None;
            self.pitch_subscription = None;
            self.vocal_editor = None;
            self.vocal_subscription = None;
            self.mic_editor = None;
            self.mic_subscription = None;
            self.aux_editor = None;
            self.aux_subscription = None;
            self.output_editor = None;
            self.output_subscription = None;
            self.available_apps = None;
        } else if let Some(editor) = &self.parameter_editor {
            editor.update(cx, |editor, cx| editor.set_busy(true, window, cx));
        }
        if let Some(editor) = &self.pitch_editor {
            editor.update(cx, |editor, cx| editor.set_busy(true, window, cx));
        }
        if let Some(editor) = &self.vocal_editor {
            editor.update(cx, |editor, cx| editor.set_busy(true, window, cx));
        }
        if let Some(editor) = &self.mic_editor {
            editor.update(cx, |editor, cx| editor.set_busy(true, window, cx));
        }
        if let Some(editor) = &self.aux_editor {
            editor.update(cx, |editor, cx| editor.set_busy(true, window, cx));
        }
        if let Some(editor) = &self.output_editor {
            editor.update(cx, |editor, cx| editor.set_busy(true, window, cx));
        }
        if let Some(available) = &self.available_apps {
            for select in [&available.picker, &available.channels] {
                select.update(cx, |state, cx| state.set_disabled(true, window, cx));
            }
        }
        let previous_preset = self.session.vocal_settings().map(|settings| settings.preset);
        let previous_apps = self.session.apps().to_vec();
        let previous_aux = self.session.aux_source();
        let previous_mixes = bound_mixes(&self.session.output_bindings());
        let mut session = std::mem::take(&mut self.session);
        cx.notify();
        cx.spawn_in(window, async move |owner, cx| {
            // These synchronous native calls MUST be outside App/entity update.
            let mut parameters = None;
            let mut apps = None;
            let mut mic_devices = None;
            let mut aux_devices = None;
            let mut output_devices = None;
            let catalog = match &operation {
                Operation::Devices | Operation::EditDevices => {
                    Some(device_catalog().map_err(|error| error.to_string()))
                }
                Operation::Start => {
                    let _ = session.start();
                    None
                }
                Operation::Editor { index, open } => {
                    let _ = session.set_editor_open(*index, *open);
                    None
                }
                Operation::Parameters { index } => {
                    parameters = Some((*index, session.effect_parameters(*index)));
                    None
                }
                Operation::SetParameter { index, id, normalized } => {
                    parameters = Some((*index, session.set_effect_parameter(*index, *id, *normalized)));
                    None
                }
                Operation::EditChain(edit) => {
                    let _ = session.edit_chain(edit.clone());
                    None
                }
                Operation::SetPitch(config) => {
                    let _ = session.set_pitch_config(*config);
                    None
                }
                Operation::SetVocalSettings(settings) => {
                    let _ = session.set_vocal_settings(*settings);
                    None
                }
                Operation::RefreshApps => {
                    apps = Some(list_apps());
                    session.error = None;
                    session.message = "앱 목록 조회 완료 · 캡처할 앱을 선택한 뒤 추가하세요.".into();
                    None
                }
                Operation::AddApp(source) => {
                    let _ = session.add_app(source.clone());
                    None
                }
                Operation::RemoveApp(index) => {
                    let _ = session.remove_app(*index);
                    None
                }
                Operation::MicDevices => {
                    mic_devices = Some(device_catalog().map(|catalog| catalog.inputs).map_err(|error| error.to_string()));
                    None
                }
                Operation::SetMic(source) => {
                    let _ = session.set_microphone(source.clone());
                    None
                }
                Operation::AuxDevices => {
                    aux_devices = Some(device_catalog().map(|catalog| catalog.inputs).map_err(|error| error.to_string()));
                    None
                }
                Operation::SetAux(source) => {
                    let _ = session.set_aux_source(source.clone());
                    None
                }
                Operation::OutputDevices => {
                    output_devices = Some(device_catalog().map(|catalog| catalog.outputs).map_err(|error| error.to_string()));
                    None
                }
                Operation::SetOutputs(bindings) => {
                    let _ = session.set_output_bindings(bindings.clone());
                    None
                }
                Operation::OpenPreset { scene, values, start } => {
                    let _ = session.stop();
                    match scene {
                        Some(path) => {
                            if session.open_with(path.clone(), *values).is_ok() && *start { let _ = session.start(); }
                        }
                        None => session.clear(),
                    }
                    None
                }
                Operation::StopAndSave(path) => {
                    let _ = session.stop_and_save(path.clone());
                    None
                }
                Operation::Stop | Operation::Close => {
                    let _ = session.stop();
                    None
                }
            };
            let _ = cx.update(move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.session = session;
                    this.selected_name = scene_name(&this.session);
                    this.busy = None;
                    if let Some(catalog) = catalog {
                        match catalog {
                            Ok(catalog) => {
                                this.session.error = None;
                                let form = cx.new(|cx| {
                                    if matches!(operation, Operation::EditDevices) {
                                        SceneForm::edit_devices(
                                            this.session.scene().expect("selected Scene to edit"),
                                            catalog, window, cx,
                                        )
                                    } else {
                                        SceneForm::new(catalog, window, cx)
                                    }
                                });
                                this.install_form(form, window, cx);
                            }
                            Err(error) => {
                                this.session.message = "장치 목록을 읽지 못했습니다. 연결을 확인하고 장치 설정을 다시 여세요.".into();
                                this.session.error = Some(error);
                            }
                        }
                    }
                    if let Some((index, Ok(parameters))) = parameters {
                        this.install_parameters(index, parameters, window, cx);
                    } else if let Some(editor) = &this.parameter_editor {
                        editor.update(cx, |editor, cx| editor.set_busy(false, window, cx));
                    }
                    if let Some(apps) = apps {
                        this.install_app_picker(apps, cx);
                    }
                    if let Some(devices) = mic_devices {
                        match devices {
                            Ok(devices) => {
                                this.session.error = None;
                                this.install_mic_editor(devices, window, cx);
                            }
                            Err(error) => {
                                this.session.message = "마이크 장치 목록을 읽지 못했습니다. 연결을 확인한 뒤 다시 조회하세요.".into();
                                this.session.error = Some(error);
                            }
                        }
                    }
                    if let Some(devices) = aux_devices {
                        match devices {
                            Ok(devices) => {
                                this.session.error = None;
                                this.install_aux_editor(devices, window, cx);
                            }
                            Err(error) => {
                                this.session.message = "AUX 장치 목록을 읽지 못했습니다. 연결을 확인한 뒤 다시 조회하세요.".into();
                                this.session.error = Some(error);
                            }
                        }
                    }
                    if let Some(devices) = output_devices {
                        match devices {
                            Ok(devices) => {
                                this.session.error = None;
                                this.install_output_editor(devices, window, cx);
                            }
                            Err(error) => {
                                this.session.message = "출력 장치 목록을 읽지 못했습니다. 연결을 확인한 뒤 다시 조회하세요.".into();
                                this.session.error = Some(error);
                            }
                        }
                    }
                    if let Some(available) = &this.available_apps {
                        for select in [&available.picker, &available.channels] {
                            select.update(cx, |state, cx| state.set_disabled(false, window, cx));
                        }
                    }
                    if let Some(editor) = &this.pitch_editor {
                        editor.update(cx, |editor, cx| {
                            if let Some(config) = this.session.pitch_config() { editor.set_current(config, cx); }
                            editor.set_busy(false, window, cx);
                        });
                    }
                    if let Some(editor) = &this.vocal_editor {
                        editor.update(cx, |editor, cx| {
                            if let Some(settings) = this.session.vocal_settings() { editor.set_current(settings, cx); }
                            editor.set_busy(false, window, cx);
                        });
                    }
                    if let Some(editor) = &this.mic_editor {
                        editor.update(cx, |editor, cx| {
                            if let Some(microphone) = this.session.microphone() {
                                editor.set_current(microphone, this.session.aux_source(), cx);
                            }
                            editor.set_busy(false, window, cx);
                        });
                    }
                    if let Some(editor) = &this.aux_editor {
                        editor.update(cx, |editor, cx| {
                            if let Some(microphone) = this.session.microphone() {
                                editor.set_current(this.session.aux_source(), (&microphone.input, microphone.channel), cx);
                            }
                            editor.set_busy(false, window, cx);
                        });
                    }
                    if let Some(editor) = &this.output_editor {
                        editor.update(cx, |editor, cx| {
                            editor.set_current(this.session.output_bindings(), cx);
                            editor.set_busy(false, window, cx);
                        });
                    }
                    // Rebind compacted app indices and changed preset availability even
                    // if a later error is reported after the worker acknowledged the edit.
                    let current_preset = this.session.vocal_settings().map(|settings| settings.preset);
                    if !live_operation || current_preset != previous_preset || this.session.apps() != previous_apps
                        || this.session.aux_source() != previous_aux
                        || bound_mixes(&this.session.output_bindings()) != previous_mixes {
                        this.install_faders(cx);
                    }
                    if !this.session.running() { this.home.meter(None); }
                    this.home.follow(&mut this.session);
                    if matches!(operation, Operation::OpenPreset { .. } | Operation::StopAndSave(_)) { this.install_home_slider(cx); }
                    cx.notify();
                });
                if matches!(operation, Operation::Close) {
                    window.remove_window();
                }
            });
        })
        .detach();
    }

    fn install_faders(&mut self, cx: &mut Context<Self>) {
        self.faders.clear();
        self.subscriptions.clear();
        let Some(controls) = self.session.controls() else {
            return;
        };
        let mut values = vec![(
            FaderTarget::Gain(GainTarget::Master),
            controls.gain_db(GainTarget::Master).expect("master exists"),
        )];
        for mix in controls.mixes() {
            let target = mix.gain_target();
            values.push((FaderTarget::Gain(target), controls.gain_db(target).expect("configured mix")));
        }
        for source in controls.sources() {
            if source != RouteSource::Mic {
                values.push((FaderTarget::Trim(source), controls.source_trim_db(source).expect("configured source")));
            }
            for mix in controls.mixes() {
                let (_, db) = controls
                    .route_state(source, mix)
                    .expect("configured route exists");
                values.push((FaderTarget::Route(source, mix), db));
            }
        }
        for parameter in controls.vocal_parameters() {
            values.push((FaderTarget::Vocal(parameter), controls.vocal_value(parameter)));
        }
        for (target, value) in values {
            let state = cx.new(|cx| SliderState::new(target.range(), target.step(), [value], cx));
            self.subscriptions
                .push(cx.subscribe(&state, move |this, _, event, cx| {
                    let SliderEvent::Change(values) = event;
                    let _ = this.session.apply(target.command(values[0]));
                    cx.notify();
                }));
            self.faders.push(Fader { target, state });
        }
    }

    fn mute(
        &self,
        id: impl Into<ElementId>,
        label: &str,
        target: MuteTarget,
        cx: &Context<Self>,
    ) -> Switch {
        let checked = self
            .session
            .controls()
            .expect("live controls")
            .is_muted(target);
        let owner = cx.entity();
        toggle(id, label.to_owned(), checked, true).on_change(move |muted, _, _, cx| {
            owner.update(cx, |this, cx| {
                let _ = this.session.apply(LiveCommand::Mute { target, muted });
                cx.notify();
            });
        })
    }

    fn fader(
        &self,
        id: impl Into<ElementId>,
        label: &str,
        target: FaderTarget,
        value: f32,
        cx: &App,
    ) -> gpui::AnyElement {
        let state = &self
            .faders
            .iter()
            .find(|fader| fader.target == target)
            .expect("live fader installed")
            .state;
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_4()
            .child(
                slider(id, label, state, cx)
            )
            .child(
                div()
                    .w(px(70.))
                    .text_right()
                    .text_sm()
                    .child(target.value_label(value)),
            )
            .into_any_element()
    }

    fn header(&self, cx: &Context<Self>) -> Div {
        let running = self.session.running();
        let (status, color) = match self.busy {
            Some(status) => (status, MUTED),
            None if running => ("오디오 실행 중", GREEN),
            None if self.form.is_some() => ("Scene 설정", MUTED),
            None if self.session.error.is_some() => ("확인 필요", DANGER),
            None if self.session.scene().is_some() => ("시작 준비", MUTED),
            None => ("정지", MUTED),
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_5()
            .flex_shrink_0()
            .px_7()
            .py_5()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .size(px(40.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(11.))
                            .bg(rgb(ACCENT))
                            .text_color(rgb(TEXT))
                            .text_xl()
                            .font_bold()
                            .child("M"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xl().font_semibold().child("MixLive"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child("내 소리를 만들고, 보낼 곳을 정하세요."),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .mr_2()
                            .text_sm()
                            .text_color(rgb(color))
                            .child(div().size(px(6.)).rounded_full().bg(rgb(color)))
                            .child(status),
                    )
                    .children(running.then(|| {
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .mr_2()
                            .text_xs()
                            .child("전체 음소거")
                            .child(self.mute("mute-all", "전체 출력 음소거", MuteTarget::All, cx))
                    }))
                    .child(
                        button("show-home", "첫 화면", false)
                            .disabled(self.busy.is_some() || self.picking || self.form.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.show_home(window, cx))),
                    )
                    .child(
                        button("new-scene", "새 Scene", false)
                            .disabled(
                                running
                                    || self.busy.is_some()
                                    || self.picking
                                    || self.form.is_some(),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.perform(Operation::Devices, window, cx)
                            })),
                    )
                    .child(
                        button("open-scene", "Scene 열기", false)
                            .disabled(
                                running
                                    || self.busy.is_some()
                                    || self.picking
                                    || self.form.is_some(),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.choose_scene(window, cx)),
                            ),
                    )
                    .child(if running {
                        button("stop-audio", "정지", false).disabled(self.picking).on_click(cx.listener(
                            |this, _, window, cx| this.perform(Operation::Stop, window, cx),
                        ))
                    } else {
                        button("start-audio", "오디오 시작", true)
                            .disabled(
                                self.session.scene().is_none()
                                    || self.busy.is_some()
                                    || self.picking
                                    || self.form.is_some(),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.perform(Operation::Start, window, cx)
                            }))
                    }),
            )
    }

    fn live_chain_picker(&self, window: &Window, cx: &Context<Self>) -> Div {
        let disabled = self.busy.is_some() || self.picking || self.scanning_plugins;
        let mut picker = div().flex().flex_col().gap_2()
            .child(div().flex().flex_wrap().gap_2()
                .child(button("live-vst3-scan", if self.installed_plugins.is_some() { "설치된 VST3 다시 검색" } else { "설치된 VST3 검색" }, false)
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, window, cx| this.scan_plugins(window, cx))))
                .child(button("live-vst3-file", "VST3 파일 추가", false)
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, window, cx| this.choose_effect(false, window, cx))))
                .child(button("live-vst3-bundle", "VST3 폴더 추가", false)
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, window, cx| this.choose_effect(true, window, cx)))))
            .child(div().text_xs().text_color(rgb(MUTED))
                .child("추가·삭제·순서 변경은 실행 중인 체인에 적용됩니다. 위에서 아래로 처리합니다."));
        if self.scanning_plugins {
            picker = picker.child(div().text_xs().text_color(rgb(ACCENT)).child("VST3 설치 경로 조회 중"));
        }
        if let Some(installed) = &self.installed_plugins {
            let count = installed.paths.len();
            picker = picker.child(div().text_xs().text_color(rgb(MUTED))
                .child(format!("설치 경로 후보 {count}개 · 선택한 플러그인은 추가할 때 로딩합니다.")));
            if count > 0 {
                picker = picker.child(select_control("live-installed-vst3", "실행 중 추가할 VST3 선택", &installed.picker, None, window, cx))
                    .child(button("live-add-installed-vst3", "선택한 VST3 추가", false)
                        .disabled(disabled || selected(&installed.picker, cx).is_none())
                        .on_click(cx.listener(|this, _, window, cx| this.add_installed_effect(window, cx))));
            }
        }
        picker
    }

    fn live_app_picker(&self, window: &Window, cx: &Context<Self>) -> Div {
        let disabled = self.busy.is_some() || self.picking;
        let mut picker = div().flex().flex_col().gap_3().pt_3().border_t_1().border_color(rgb(BORDER))
            .child(div().text_sm().font_semibold().child(format!("실행 중 앱 소스 · {} / {MAX_APPS}", self.session.apps().len())))
            .child(button("refresh-live-apps", "앱 목록 새로고침", false)
                .disabled(disabled)
                .on_click(cx.listener(|this, _, window, cx| this.perform(Operation::RefreshApps, window, cx))));
        if let Some(available) = &self.available_apps {
            picker = picker
                .child(select_control("live-app-picker", "실행 중 추가할 앱", &available.picker, None, window, cx))
                .child(select_control("live-app-channels", "새 앱의 입력 채널", &available.channels, None, window, cx))
                .child(button("add-live-app", "선택한 앱 추가", true)
                    .disabled(disabled || self.selected_app(cx).is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.add_selected_app(window, cx))));
        }
        picker.child(div().text_xs().text_color(rgb(MUTED))
            .child("새 앱은 모든 출력 연결이 꺼진 상태로 추가됩니다. 소스별 보내기에서 연결할 출력을 켜세요. 앱 단위로 캡처하며 브라우저 탭은 구분하지 않습니다."))
    }

    fn scene_summary(&self, window: &Window, cx: &Context<Self>) -> gpui::AnyElement {
        let Some(scene) = self.session.scene() else {
            let (title, description) = if self.busy.is_some() {
                (
                    self.selected_name.clone(),
                    "오디오 경로를 준비하거나 정리하고 있습니다. 잠시 기다려 주세요.",
                )
            } else {
                (
                    "새 Scene으로 시작하세요".to_owned(),
                    "장치를 선택해 새 Scene을 만들거나, 저장한 파일을 열어 주세요.",
                )
            };
            return panel()
                .py_12()
                .items_center()
                .gap_3()
                .child(div().text_2xl().font_semibold().child(title))
                .child(div().text_sm().text_color(rgb(MUTED)).child(description))
                .into_any_element();
        };
        let route = &scene.route;
        let microphone = self.session.microphone().expect("selected Scene microphone");
        let mut sources = panel()
            .flex_1()
            .min_w_0()
            .gap_4()
            .child(section_title("01", "소스"))
            .child(device(
                "내 목소리",
                &microphone.input,
                format!(
                    "입력 채널 {} · 입력 보정 {:+.1} dB",
                    microphone.channel, route.input_gain_db
                ),
            ));
        if self.session.running() {
            sources = sources.child(button("edit-live-mic", "실행 중 마이크 변경", false)
                .disabled(self.busy.is_some() || self.picking)
                .on_click(cx.listener(|this, _, window, cx| this.perform(Operation::MicDevices, window, cx))));
        }
        if let Some(aux) = self.session.aux_source() {
            let trim = self.session.controls().map_or(route.aux_gain_db, |controls| {
                controls.source_trim_db(RouteSource::Aux).expect("configured AUX")
            });
            sources = sources.child(device(
                "AUX / MR",
                &aux.input,
                format!(
                    "입력 채널 {} · {trim:+.1} dB",
                    channels(&aux.channels),
                ),
            ));
        } else {
            sources = sources.child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("AUX / MR 미선택"),
            );
        }
        if self.session.running() {
            sources = sources.child(button("edit-live-aux", "실행 중 AUX 설정", false)
                .disabled(self.busy.is_some() || self.picking)
                .on_click(cx.listener(|this, _, window, cx| this.perform(Operation::AuxDevices, window, cx))));
        }

        for (index, app) in self.session.apps().iter().enumerate() {
            let trim = self.session.controls().map_or(app.gain_db, |controls| {
                controls.source_trim_db(RouteSource::App(index)).expect("configured app")
            });
            sources = sources.child(device("앱 캡처", &app.path,
                format!("App {} · 채널 {} · {trim:+.1} dB", index + 1, channels(&app.channels))));
        }
        if self.session.running() {
            sources = sources.child(self.live_app_picker(window, cx));
        }

        let vocal = self.session.controls().map_or_else(|| route.vocal_config(), |controls| controls.vocal_config());
        let mut sound = panel()
            .flex_1()
            .min_w_0()
            .gap_4()
            .child(section_title("02", "보컬 체인"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .font_semibold()
                            .child(format!("내장 보정 · {}", vocal.preset)),
                    )
                    .child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                        "보정 비율 {:.0}% · 이후 VST3 {}개",
                        vocal.strength * 100.0,
                        self.session.effects().len()
                    )))
                    .children((vocal.preset != mixlive_effects::Preset::Off).then(|| div().text_xs().text_color(rgb(MUTED)).child(format!(
                        "HPF {:.0} Hz · EQ {:+.1}/{:+.1}/{:+.1} dB", vocal.eq.hpf_hz, vocal.eq.body_db, vocal.eq.presence_db, vocal.eq.air_db))))
                    .child(div().text_xs().text_color(rgb(MUTED)).child(if vocal.reverb.mix == 0.0 {
                        "스테레오 리버브 · 꺼짐".to_owned()
                    } else {
                        format!("리버브 {:.1}% · {:.2} s · pre-delay {:.1} ms", vocal.reverb.mix * 100.0,
                            vocal.reverb.decay_secs, vocal.reverb.predelay_ms)
                    }))
                    .child(div().text_xs().text_color(rgb(MUTED)).child(if vocal.echo.mix == 0.0 {
                        "스테레오 에코 · 꺼짐".to_owned()
                    } else {
                        format!("에코 {:.1}% · {:.1} ms · 피드백 {:.1}%", vocal.echo.mix * 100.0, vocal.echo.time_ms, vocal.echo.feedback * 100.0)
                    })),
            );
        if self.session.running() {
            sound = sound.child(self.live_chain_picker(window, cx));
        }
        let effects = self.session.effects();
        if effects.is_empty() {
            sound = sound.child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("선택된 VST3 없음"),
            );
        }
        for (index, effect) in effects.iter().enumerate() {
            let name = effect
                .plugin
                .file_name()
                .unwrap_or(effect.plugin.as_os_str())
                .to_string_lossy()
                .into_owned();
            let bypassed = self.session.controls().map_or(effect.bypassed, |controls| {
                controls.effect_bypassed(index).expect("configured live VST3 slot")
            });
            sound = sound.child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .w_5()
                            .text_sm()
                            .text_color(rgb(ACCENT))
                            .child(format!("{:02}", index + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().truncate().text_sm().child(name))
                            .child(div().text_xs().text_color(rgb(MUTED)).child(
                                if self.session.running() {
                                    "현재 실행 인스턴스"
                                } else if effect.state.is_some() {
                                    "저장된 시작 상태"
                                } else {
                                    "플러그인 기본 시작 상태"
                                },
                            ))
                            .child(div().text_xs().text_color(rgb(MUTED)).child(
                                if bypassed { "우회 · 지연 유지" } else { "효과 적용" },
                            ))
                            .children(self.session.running().then(|| {
                                let label = if bypassed { "우회 끄기" } else { "우회 켜기" };
                                button(("vst3-bypass", index), label, false)
                                    .accessibility_label(format!("VST3 {} {label}", index + 1))
                                    .disabled(self.busy.is_some() || self.picking)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let _ = this.session.apply(LiveCommand::EffectBypass { index, bypassed: !bypassed });
                                        cx.notify();
                                    }))
                            }))
                            .children(self.session.running().then(|| {
                                let open = !self.session.editor_is_open(index);
                                let label = if open { "원본 창 열기" } else { "원본 창 닫기" };
                                button(("vst3-editor", index), label, false)
                                    .accessibility_label(format!("VST3 {} {label}", index + 1))
                                    .disabled(self.busy.is_some() || self.picking)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.perform(Operation::Editor { index, open }, window, cx);
                                    }))
                            }))
                            .children(self.session.running().then(|| {
                                button(("vst3-parameters", index), "파라미터 편집", false)
                                    .accessibility_label(format!("VST3 {} 파라미터 편집", index + 1))
                                    .disabled(self.busy.is_some() || self.picking)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.perform(Operation::Parameters { index }, window, cx);
                                    }))
                            }))
                            .children(self.session.running().then(|| {
                                let disabled = self.busy.is_some() || self.picking;
                                div().flex().flex_wrap().gap_2()
                                    .child(button(("live-vst3-up", index), "위로", false)
                                        .accessibility_label(format!("VST3 {} 위로", index + 1))
                                        .disabled(disabled || index == 0)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.perform(Operation::EditChain(ChainEdit::Move { from: index, to: index.saturating_sub(1) }), window, cx);
                                        })))
                                    .child(button(("live-vst3-down", index), "아래로", false)
                                        .accessibility_label(format!("VST3 {} 아래로", index + 1))
                                        .disabled(disabled || index + 1 == effects.len())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.perform(Operation::EditChain(ChainEdit::Move { from: index, to: index + 1 }), window, cx);
                                        })))
                                    .child(button(("live-vst3-remove", index), "삭제", false)
                                        .accessibility_label(format!("VST3 {} 삭제", index + 1))
                                        .disabled(disabled)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.perform(Operation::EditChain(ChainEdit::Remove { index }), window, cx);
                                        })))
                            })),
                    ),
            );
        }
        sound = sound
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("AUX / MR과 앱 소스는 보컬 체인을 거치지 않습니다."),
            )
            .child(
                button("edit-sound", "보컬 설정", false)
                    .disabled(
                        self.session.running()
                            || self.busy.is_some()
                            || self.picking
                            || self.form.is_some(),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.edit_sound(window, cx))),
            );

        let mut destinations = panel()
            .flex_1()
            .min_w_0()
            .gap_4()
            .child(section_title("03", "목적지"));
        let bindings = self.session.output_bindings();
        for mix in RouteMix::ALL {
            let label = match mix { RouteMix::Output => "주 출력", RouteMix::Send => "추가 송출", RouteMix::Broadcast => "방송 송출" };
            if let Some(binding) = bindings.iter().find(|binding| binding.mix == mix) {
                destinations = destinations.child(device(label, &binding.output,
                    format!("출력 채널 {}", channels(&binding.channels))));
            } else {
                destinations = destinations.child(div().text_sm().text_color(rgb(MUTED)).child(format!("{label} 미선택")));
            }
        }
        if self.session.running() {
            destinations = destinations.child(button("edit-live-outputs", "실행 중 출력 설정", false)
                .disabled(self.busy.is_some() || self.picking)
                .on_click(cx.listener(|this, _, window, cx| this.open_output_editor(window, cx))));
        }
        destinations = destinations.child(
            button("edit-devices", "장치·출력 설정", false)
                .disabled(
                    self.session.running()
                        || self.busy.is_some()
                        || self.picking
                        || self.form.is_some(),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.perform(Operation::EditDevices, window, cx)
                })),
        );

        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(rgb(MUTED)).child("현재 Scene"))
                            .child(
                                div()
                                    .truncate()
                                    .text_lg()
                                    .font_semibold()
                                    .child(self.selected_name.clone()),
                            )
                            .child(
                                div().truncate().text_xs().text_color(rgb(MUTED)).child(
                                    self.session
                                        .path()
                                        .expect("loaded Scene path")
                                        .display()
                                        .to_string(),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("열기만으로 오디오가 시작되지 않습니다."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_4()
                    .items_start()
                    .child(sources)
                    .child(sound)
                    .child(destinations),
            )
            .into_any_element()
    }

    fn live_vocal(&self, cx: &Context<Self>) -> Div {
        let controls = self.session.controls().expect("running session");
        let config = controls.vocal_config();
        let mut fields = div().flex().flex_wrap().gap_4();
        let mut eq_fields = div().flex().flex_wrap().gap_4();
        for parameter in controls.vocal_parameters() {
            let label = match parameter {
                VocalParameter::Trim => "입력 trim",
                VocalParameter::Strength => "보정 비율",
                VocalParameter::Compressor => "컴프레서 threshold",
                VocalParameter::Deesser => "디에서 threshold",
                VocalParameter::ReverbMix => "리버브 비율",
                VocalParameter::ReverbDecay => "잔향 시간",
                VocalParameter::EchoMix => "에코 비율",
                VocalParameter::EchoFeedback => "에코 피드백",
                VocalParameter::CompressorRatio => "컴프레서 ratio",
                VocalParameter::CompressorAttack => "컴프레서 attack",
                VocalParameter::CompressorRelease => "컴프레서 release",
                VocalParameter::DeesserMaximum => "디에서 최대 감쇠",
                VocalParameter::EqHpf => "하이패스 주파수",
                VocalParameter::EqBody => "저역 · 180 Hz",
                VocalParameter::EqPresence => "존재감 · 2.8 kHz",
                VocalParameter::EqAir => "고역 · 7.5 kHz",
            };
            let is_eq = matches!(parameter, VocalParameter::EqHpf | VocalParameter::EqBody | VocalParameter::EqPresence | VocalParameter::EqAir);
            let field = div().min_w(px(if is_eq { 180. } else { 250. })).flex_1().flex().flex_col().gap_1()
                .child(div().text_sm().font_semibold().child(label))
                .child(self.fader(("vocal-param", parameter as usize), &format!("실시간 {label}"),
                    FaderTarget::Vocal(parameter), controls.vocal_value(parameter), cx));
            if is_eq { eq_fields = eq_fields.child(field); }
            else { fields = fields.child(field); }
        }
        let hint = if config.preset == mixlive_effects::Preset::Off {
            "EQ/다이내믹스 프리셋이 꺼져 있습니다. 실행 중 보컬 설정에서 프리셋을 적용하면 EQ/다이내믹스를 조절할 수 있습니다."
        } else {
            "보정 비율을 0으로 내리면 EQ/다이내믹스를 우회합니다. 리버브와 에코는 별도로 조절합니다."
        };
        panel().gap_3()
            .child(div().flex().items_center().justify_between().gap_3()
                .child(div().font_semibold().child("실시간 보컬 보정"))
                .child(div().text_xs().text_color(rgb(MUTED))
                    .child(format!("{} · pre-delay {:.1} ms · echo {:.1} ms", config.preset, config.reverb.predelay_ms, config.echo.time_ms))))
            .child(button("edit-live-vocal", "실행 중 보컬 설정", false)
                .disabled(self.busy.is_some() || self.picking)
                .on_click(cx.listener(|this, _, window, cx| this.open_vocal_editor(window, cx))))
            .children((config.preset != mixlive_effects::Preset::Off).then(|| div().flex().flex_col().gap_3()
                .pb_4().border_b_1().border_color(rgb(BORDER))
                .child(div().text_sm().font_semibold().child("실시간 EQ"))
                .child(eq_fields)
                .child(div().text_xs().text_color(rgb(MUTED))
                    .child("하이패스는 절대 주파수입니다. 저역·존재감·고역은 선택한 프리셋의 EQ에 더하는 값입니다."))))
            .child(fields)
            .child(div().text_xs().text_color(rgb(MUTED)).child(hint))
            .child(div().text_xs().text_color(rgb(MUTED))
                .child("슬라이더 조절값은 약 10 ms에 걸쳐 반영됩니다. 프리셋·pre-delay·에코 시간은 실행 중 보컬 설정에서 함께 적용하며, 정지 후 새 Scene 저장으로 보존할 수 있습니다."))
    }

    fn mixer(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let controls = self.session.controls().expect("running session");
        let levels = self.session.levels.as_ref();
        let apps = self.session.apps();
        let pitch_config = self.session.pitch_config().expect("running pitch configuration");
        let mut source_mutes = div().flex().items_center().gap_5().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .child("내 목소리 음소거")
                .child(self.mute("mute-mic", "내 목소리 음소거", MuteTarget::Mic, cx)),
        );
        if controls.has_aux() {
            source_mutes = source_mutes.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child("AUX / MR 음소거")
                    .child(self.mute("mute-aux", "AUX / MR 음소거", MuteTarget::Aux, cx)),
            );
        }
        let mut routing = panel().flex_1().min_w_0().gap_5().child(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(div().font_semibold().child("소스별 보내기"))
                .child(source_mutes)
                .child(peak_meter("마이크 입력 · trim 전", levels.map(|l| l.mic_input)))
                .child(div().flex().flex_col().gap_1().child(div().text_xs().text_color(rgb(MUTED)).child(format!("마이크 원신호 음정 · A4 = 440 Hz · {} {} · {}", mixlive_audio_windows::config::PitchScale::NAMES[usize::from(pitch_config.key)], pitch_config.scale.name(), if pitch_config.strength > 0.0 { "보정 사용" } else { "검출 전용" })))
                    .child(match levels.and_then(|l| l.pitch) {
                        Some(pitch) => div().flex().items_center().gap_3()
                            .child(div().font_semibold().text_color(rgb(ACCENT)).child(pitch.note_name()))
                            .child(div().text_sm().child(format!("{:.1} Hz · {:+.1} cent", pitch.frequency_hz, pitch.cents)))
                            .child(div().text_xs().text_color(rgb(MUTED)).child(format!("명료도 {:.0}%", pitch.clarity * 100.0))),
                        None => div().text_sm().text_color(rgb(MUTED)).child("명확한 음정 없음"),
                    })
                    .children(levels.and_then(|l| l.pitch).map(|pitch| div().text_sm().child(format!("스케일 목표 {} · 편차 {:+.1} cent", pitch.target_note_name(), pitch.target_cents))))
                    .children((pitch_config.strength > 0.0).then(|| div().text_xs().text_color(rgb(MUTED)).child(format!("보정 설정 {:.0}% · retune {:.1} ms · 원신호 기준 계측, 보정 후 주파수 측정 아님", pitch_config.strength * 100.0, pitch_config.retune_ms))))
                    .child(button("edit-live-pitch", "실행 중 음정 설정", false)
                        .disabled(self.busy.is_some() || self.picking)
                        .on_click(cx.listener(|this, _, window, cx| this.open_pitch_editor(window, cx)))))
                .child(peak_meter("내장 보정 후 · VST3 전", levels.map(|l| l.vocal.output_peak)))
                .child(peak_meter("보컬 체인 후 · mute 전", levels.map(|l| l.voice)))
                .children(controls.has_aux().then(|| {
                    div().flex().flex_col().gap_2()
                        .child(peak_meter("AUX 입력 · trim/mute 전", levels.and_then(|l| l.aux_input)))
                        .child(div().text_sm().child("AUX / MR 입력 trim"))
                        .child(self.fader("aux-trim", "AUX / MR 입력 trim", FaderTarget::Trim(RouteSource::Aux),
                            controls.source_trim_db(RouteSource::Aux).expect("configured AUX"), cx))
                }))
                .children(levels.map(|l| {
                    div().text_xs().text_color(rgb(MUTED)).child(format!(
                        "내장 보정 GR · 컴프레서 {:.1} / 디에서 {:.1} dB",
                        l.vocal.compression_db, l.vocal.deessing_db))
                })),
        );
        for (index, app) in apps.iter().enumerate() {
            let label = source_name(RouteSource::App(index), apps);
            routing = routing.child(div().flex().flex_col().gap_2().pt_3().border_t_1().border_color(rgb(BORDER))
                .child(div().flex().items_center().justify_between().gap_2()
                    .child(div().flex_1().min_w_0().font_semibold().child(label.clone()))
                    .child(self.mute(("mute-app", index), &format!("{label} 음소거"), MuteTarget::App(index), cx))
                    .child(button(("remove-live-app", index), "삭제", false)
                        .accessibility_label(format!("{label} 삭제"))
                        .disabled(self.busy.is_some() || self.picking)
                        .on_click(cx.listener(move |this, _, window, cx| this.perform(Operation::RemoveApp(index), window, cx)))))
                .child(peak_meter("앱 입력 · trim/mute 전", levels.and_then(|l| l.app_inputs[index])))
                .child(div().text_sm().child("입력 trim"))
                .child(self.fader(("app-trim", index), &format!("{label} 입력 trim"),
                    FaderTarget::Trim(RouteSource::App(index)),
                    controls.source_trim_db(RouteSource::App(index)).expect("configured app"), cx))
                .child(div().text_xs().text_color(rgb(MUTED)).truncate().child(app.path.clone())));
        }
        for mix in controls.mixes() {
            let destination = mix_name(mix);
            let mut group = div()
                .flex()
                .flex_col()
                .gap_3()
                .pt_4()
                .border_t_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .text_color(rgb(MUTED))
                        .child(format!("{destination}에 보내기")),
                );
            for (source_index, source) in controls.sources().enumerate() {
                let source_label = source_name(source, apps);
                let (enabled, db) = controls
                    .route_state(source, mix)
                    .expect("configured route exists");
                let key = source_index * RouteMix::ALL.len() + mix.index();
                let owner = cx.entity();
                group = group.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(div().text_sm().child(source_label.clone()))
                                .child(
                                    toggle(
                                        ("route-enabled", key),
                                        format!("{source_label} → {destination}"),
                                        enabled,
                                        false,
                                    )
                                    .on_change(
                                        move |enabled, _, _, cx| {
                                            owner.update(cx, |this, cx| {
                                                let _ = this.session.apply(LiveCommand::Route {
                                                    source,
                                                    mix,
                                                    enabled,
                                                });
                                                cx.notify();
                                            });
                                        },
                                    ),
                                ),
                        )
                        .child(self.fader(
                            ("route-level", key),
                            &format!("{source_label} → {destination} 음량"),
                            FaderTarget::Route(source, mix),
                            db,
                            cx,
                        )),
                );
            }
            routing = routing.child(group);
        }

        let master_db = controls.gain_db(GainTarget::Master).expect("master exists");
        let mut output = panel().w(px(330.)).flex_shrink_0().gap_4()
            .child(div().font_semibold().child("최종 출력 음량"))
            .child(div().flex().flex_col().gap_1()
                .child(div().text_sm().child("전체 음량"))
                .child(div().text_xs().text_color(rgb(MUTED)).child("모든 출력에 공통 적용됩니다."))
                .child(self.fader("master-level", "전체 출력 음량",
                    FaderTarget::Gain(GainTarget::Master), master_db, cx)));
        for mix in controls.mixes() {
            let slot = mix.index();
            let name = mix_name(mix);
            let target = mix.gain_target();
            let db = controls.gain_db(target).expect("configured mix");
            let meter_label = match mix {
                RouteMix::Output => "모니터 믹스 peak",
                RouteMix::Send => "통화 믹스 peak",
                RouteMix::Broadcast => "방송 믹스 peak",
            };
            output = output.child(div().flex().flex_col().gap_2()
                .pt_4().border_t_1().border_color(rgb(BORDER))
                .child(peak_meter(meter_label, levels.and_then(|l| l.outputs[slot])))
                .child(peak_meter("리미터 전 peak", levels.and_then(|l| l.limiters[slot].map(|m| m.input_peak))))
                .child(div().text_xs().text_color(rgb(MUTED)).child(levels.and_then(|l| l.limiters[slot]).map_or_else(|| "리미터 GR —".to_owned(), |m| format!("리미터 GR {:.1} dB", m.reduction_db))))
                .child(div().text_sm().font_semibold().child(name))
                .child(self.fader(("mix-level", slot), &format!("{name} 추가 감쇠"),
                    FaderTarget::Gain(target), db, cx))
                .child(div().text_xs().text_color(rgb(MUTED)).child(format!("최종 감쇠: {:.1} dB", master_db + db)))
                .child(div().flex().items_center().justify_between().text_sm()
                    .child("음소거")
                    .child(self.mute(("mute-mix", slot), &format!("{name} 음소거"), mix.mute_target(), cx))));
        }
        output = output.child(div().text_xs().text_color(rgb(MUTED)).pt_3().child(
            "믹스별 스테레오 리미터는 출력 sample peak를 0.98 이하로 제한합니다. true peak·피드백 방지·청력 보호 기능은 아닙니다. 음소거는 독립적으로 유지됩니다.",
        ));

        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div().flex().items_center().justify_between().gap_4().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(div().text_lg().font_semibold().child("라이브 믹서"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child("이번 실행에만 적용"),
                        ),
                ),
            )
            .child(self.live_vocal(cx))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_4()
                    .child(routing)
                    .child(output),
            )
            .into_any_element()
    }

    fn diagnostics(&self, cx: &Context<Self>) -> Div {
        let mut content = panel().gap_3().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .child(self.session.message.clone()),
                )
                .child(
                    button(
                        "toggle-details",
                        if self.details {
                            "상세 상태 접기"
                        } else {
                            "상세 상태 펼치기"
                        },
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.details = !this.details;
                        cx.notify();
                    })),
                ),
        );
        if self.session.running() {
            content = content.child(
                button("save-running-scene", "정지 후 새 Scene 저장", true)
                    .disabled(self.picking || self.busy.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.choose_snapshot_path(window, cx))),
            );
        } else if let Some(scene) = self.session.scene() {
            let initial = mixlive_audio_windows::control::LiveControls::from_route(&scene.route)
                .expect("loaded Scene validated");
            content = content.child(detail_text("저장된 믹서 시작 설정", &initial.describe()));
        }
        if self.details {
            if !self.session.device_details.is_empty() {
                content = content.child(detail_text("시작 시 장치·소스 설정", &self.session.device_details));
            }
            if !self.session.timing.is_empty() {
                content = content.child(detail_text(
                    "보고된 버퍼 / 큐 정보 · 실측 왕복 지연 아님",
                    &self.session.timing.join("\n"),
                ));
            }
            if !self.session.report.is_empty() {
                content = content.child(detail_text("엔진 상태", &self.session.report));
            }
            if self.session.device_details.is_empty() && self.session.report.is_empty() {
                content = content.child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child("오디오 시작 후 실제 엔진 상태를 표시합니다."),
                );
            }
        }
        content
    }
}

/// Draws the caption in the app's own color. The system still owns moving, snapping and closing.
fn title_bar(window: &Window) -> Div {
    let control = |id: &'static str, icon: &'static str, area: WindowControlArea, hover: u32| {
        div().id(id).w(px(46.)).h_full().flex().items_center().justify_center()
            .font_family(home::ICON_FONT).text_size(px(10.)).text_color(rgb(MUTED))
            .window_control_area(area)
            .hover(|style| style.bg(rgb(hover)).text_color(rgb(TEXT)))
            .child(icon)
    };
    div().flex().flex_shrink_0().h(px(32.)).w_full().bg(rgb(BACKGROUND))
        .child(div().flex_1().h_full().window_control_area(WindowControlArea::Drag))
        .child(control("window-min", "\u{e921}", WindowControlArea::Min, RAISED))
        .child(control("window-max", if window.is_maximized() { "\u{e923}" } else { "\u{e922}" }, WindowControlArea::Max, RAISED))
        .child(control("window-close", "\u{e8bb}", WindowControlArea::Close, 0xc42b1c))
}

impl Render for MixLive {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let screen = if self.home.settings { self.settings_screen(window, cx) } else { self.home_screen(cx) };
        div().size_full().flex().flex_col().bg(rgb(BACKGROUND))
            .child(title_bar(window))
            .child(div().flex_1().min_h_0().child(screen))
    }
}

impl MixLive {
    fn settings_screen(&self, window: &Window, cx: &Context<Self>) -> Div {
        let mut body = ScrollArea::new("workspace", &self.workspace_scroll)
            .accessibility_label("Scene 작업 영역")
            .flex_1()
            .min_h_0()
            .content_styles(|style| style.flex().flex_col().gap_6().px_7().py_6())
            .scrollbar_styles(|styles| styles.thumb(|thumb| thumb.bg(rgb(MUTED)).radius(px(3.))));
        if let Some(error) = &self.session.error
            && self.form.is_none()
        {
            body = body.child(
                panel()
                    .border_color(rgb(DANGER))
                    .gap_2()
                    .child(
                        div()
                            .font_semibold()
                            .text_color(rgb(DANGER))
                            .child("오디오 설정을 확인해 주세요"),
                    )
                    .child(div().text_sm().child(error.clone())),
            );
        }
        if let Some(form) = &self.form {
            body = body.child(form.clone());
        } else {
            if self.session.running()
                && let Some(editor) = &self.output_editor
            {
                body = body.child(editor.clone());
            }
            if self.session.running()
                && let Some(editor) = &self.mic_editor
            {
                body = body.child(editor.clone());
            }
            if self.session.running()
                && let Some(editor) = &self.aux_editor
            {
                body = body.child(editor.clone());
            }
            if self.session.running()
                && let Some(editor) = &self.vocal_editor
            {
                body = body.child(editor.clone());
            }
            if self.session.running()
                && let Some(editor) = &self.pitch_editor
            {
                body = body.child(editor.clone());
            }
            if self.session.running()
                && let Some(editor) = &self.parameter_editor
            {
                body = body.child(editor.clone());
            }
            body = body.child(self.scene_summary(window, cx));
            if self.session.running() {
                body = body.child(self.mixer(cx));
            }
            if self.busy.is_none()
                && (self.session.scene().is_some() || self.session.error.is_some())
            {
                body = body.child(self.diagnostics(cx));
            }
        }
        div().size_full().flex().flex_col().bg(rgb(BACKGROUND)).text_color(rgb(TEXT))
            .font_family(self.font).text_sm()
            .child(self.header(cx))
            .child(body)
            .child(div().flex_shrink_0().px_7().py_3().border_t_1().border_color(rgb(BORDER)).text_xs().text_color(rgb(MUTED))
                .child("여기서 연 Scene은 첫 화면에서 고른 버튼(노래·말하기)에 연결됩니다. 첫 화면의 세 값은 저절로 저장되고, 나머지 변경은 일반 정지 시 버려집니다. 정지 후 새 Scene 저장을 선택하면 현재 마이크·AUX·앱 소스·출력·믹서·보컬 설정과 VST3 상태를 보존합니다."))
    }
}

/// Scale the measured sample peak over a -60..0 dBFS rail; silence is not -60 dBFS.
fn peak_display(peak: Option<f32>) -> (f32, String, u32) {
    match peak {
        None => (0.0, "측정 대기".into(), MUTED),
        Some(0.0) => (0.0, "−∞ dBFS".into(), GREEN),
        Some(peak) => {
            let db = 20.0 * peak.log10();
            let fill = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
            (fill, format!("{db:.1} dBFS"), if db >= 0.0 { DANGER } else if db >= -6.0 { ORANGE } else { GREEN })
        }
    }
}

fn peak_meter(label: &'static str, peak: Option<f32>) -> Div {
    let (fill, value, color) = peak_display(peak);
    div().flex().flex_col().gap_1()
        .child(div().flex().items_center().justify_between().gap_2()
            .child(div().text_xs().text_color(rgb(MUTED)).child(label))
            .child(div().text_xs().text_color(rgb(color)).child(value)))
        .child(div().h(px(6.)).w_full().rounded_full().bg(rgb(BORDER)).overflow_hidden()
            .child(div().h_full().w(relative(fill)).rounded_full().bg(rgb(color))))
}

fn scene_name(session: &Session) -> String {
    session
        .path()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn channels(values: &[u16]) -> String {
    values
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn source_name(source: RouteSource, apps: &[AppSource]) -> String {
    match source {
        RouteSource::Mic => "내 목소리".into(),
        RouteSource::Aux => "AUX / MR".into(),
        RouteSource::App(index) => {
            let app = &apps[index];
            let name = std::path::Path::new(&app.path).file_name().and_then(|name| name.to_str()).unwrap_or(&app.path);
            format!("App {} · {name}", index + 1)
        }
    }
}

pub(crate) fn mix_name(mix: RouteMix) -> &'static str {
    match mix {
        RouteMix::Output => "모니터",
        RouteMix::Send => "통화 송출",
        RouteMix::Broadcast => "방송 송출",
    }
}

pub(crate) fn panel() -> Div {
    div()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .p_5()
        .rounded(px(16.))
        .border_1()
        .border_color(rgb(SURFACE))
        .bg(rgb(SURFACE))
}

pub(crate) fn section_title(number: &'static str, title: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().text_xs().text_color(rgb(ACCENT)).child(number))
        .child(div().font_semibold().child(title))
}

fn device(label: &'static str, id: &str, detail: String) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_sm().font_semibold().child(label))
        .child(div().text_xs().text_color(rgb(MUTED)).child(detail))
        .child(
            div()
                .truncate()
                .text_xs()
                .text_color(rgb(MUTED))
                .child(id.to_owned()),
        )
}

fn detail_text(label: &'static str, text: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .pt_3()
        .border_t_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(rgb(MUTED))
                .child(label),
        )
        .child(div().text_xs().child(text.to_owned()))
}

pub(crate) fn button(id: impl Into<ElementId>, label: &'static str, primary: bool) -> Button {
    Button::new(id)
        .accessibility_label(label)
        .child(label)
        .h(px(38.))
        .px_4()
        .rounded(px(10.))
        .border_1()
        .border_color(rgb(if primary { ACCENT } else { RAISED }))
        .bg(rgb(if primary { ACCENT } else { RAISED }))
        .text_color(rgb(TEXT))
        .text_sm()
        .font_semibold()
        .hover(|style| style.opacity(0.85))
        .focus_visible(|style| style.border_color(rgb(TEXT)))
        .styles(|styles| styles.disabled(|style| style.opacity(0.4)))
}

fn slider(id: impl Into<ElementId>, label: &str, state: &Entity<SliderState>, cx: &App) -> Slider {
    let percentage = state.read(cx).percentage(0);
    Slider::new(id, state)
        .accessibility_label(label.to_owned())
        .relative()
        .flex_1()
        .h(px(28.))
        .rounded(px(5.))
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(relative(0.5))
                .mt(px(-2.))
                .h(px(4.))
                .rounded_full()
                .bg(rgb(BORDER)),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .top(relative(0.5))
                .mt(px(-2.))
                .h(px(4.))
                .w(relative(percentage))
                .rounded_full()
                .bg(rgb(ACCENT)),
        )
        .child(
            SliderThumb::new(state, 0)
                .accessibility_label(label.to_owned())
                .absolute()
                .left(relative(percentage))
                .top(relative(0.5))
                .ml(px(-10.))
                .mt(px(-10.))
                .size(px(20.))
                .rounded_full()
                .border_2()
                .border_color(rgb(TEXT))
                .focus_visible(|style| style.border_color(rgb(ACCENT)))
                .bg(rgb(TEXT)),
        )
}

fn toggle(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    mute: bool,
) -> Switch {
    Switch::new(id)
        .accessibility_label(label)
        .checked(checked)
        .relative()
        .w(px(46.))
        .h(px(28.))
        .rounded_full()
        .bg(rgb(match (checked, mute) {
            (true, true) => DANGER,
            (true, false) => GREEN,
            (false, _) => BORDER,
        }))
        .border_2()
        .border_color(gpui::transparent_black())
        .focus_visible(|style| style.border_color(rgb(ACCENT)))
        .child(
            div()
                .absolute()
                .top(px(1.))
                .left(px(if checked { 19. } else { 1. }))
                .size(px(22.))
                .rounded_full()
                .bg(rgb(TEXT)),
        )
}

pub fn run(scene: Option<PathBuf>) {
    gpui_platform::application().run(move |cx| {
        gpui_deck::init(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("MixLive".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                window_bounds: Some(WindowBounds::centered(home::home_size(), cx)),
                window_min_size: Some(size(px(400.), px(560.))),
                app_id: Some("MixLive".into()),
                ..Default::default()
            },
            move |window, cx| {
                let view = cx.new(|cx| MixLive::new(scene, window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            },
        )
        .expect("failed to open MixLive window");
        cx.activate(true);
    });
}

#[cfg(test)]
mod meter_tests {
    use super::*;
    #[test]
    fn sample_peak_display_has_a_logarithmic_scale_and_no_synthetic_signal() {
        assert_eq!(peak_display(None).0, 0.0);
        assert_eq!(peak_display(Some(0.0)).1, "−∞ dBFS");
        assert_eq!(peak_display(Some(0.0001)).0, 0.0);
        assert!((peak_display(Some(10.0_f32.powf(-30.0 / 20.0))).0 - 0.5).abs() < 1e-6);
        assert_eq!(peak_display(Some(1.0)), (1.0, "0.0 dBFS".into(), DANGER));
        assert_eq!(peak_display(Some(2.0)), (1.0, "6.0 dBFS".into(), DANGER));
    }
}
