//! The everyday screen: one power button, two presets and the few controls used while talking
//! or singing. Everything else stays on the settings screen, over the same session.

use super::*;

const HOME_SIZE: (f32, f32) = (400., 708.);
const SETTINGS_SIZE: (f32, f32) = (1120., 840.);
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// Quietest audible slider position. The far left is silent.
const LISTEN_FLOOR_DB: f32 = -48.0;
/// Part of Windows 11, the only supported system.
pub(super) const ICON_FONT: &str = "Segoe Fluent Icons";
const SELECTED: u32 = 0x636366;
const POWER_ICON: &str = "\u{e7e8}";
const SETTINGS_ICON: &str = "\u{e713}";

pub(super) fn home_size() -> gpui::Size<gpui::Pixels> { size(px(HOME_SIZE.0), px(HOME_SIZE.1)) }

pub(super) struct Home {
    /// None when the remembered file could not be read. It is then left untouched.
    file: Option<PathBuf>,
    presets: Presets,
    changed: Option<Instant>,
    pub(super) settings: bool,
    /// Initial setup started here and returns here once it is saved.
    pub(super) setting_up: bool,
    mic_peak: f32,
    send_name: Option<String>,
    listen: Option<(Entity<SliderState>, Subscription)>,
}

impl Home {
    /// Opens only Scene files. Devices and plugins still wait for the power button.
    pub(super) fn load(scene: Option<PathBuf>, session: &mut Session) -> Self {
        let mut file = Presets::default_path();
        let mut presets = Presets::default();
        let mut failure = None;
        if let Some(path) = &file {
            match Presets::read(path) {
                Ok(read) => presets = read,
                Err(error) => {
                    failure = Some(format!("기억해 둔 설정을 읽지 못했습니다 ({}): {error}", path.display()));
                    file = None;
                }
            }
        }
        let scene = scene.map(|path| std::path::absolute(&path).unwrap_or(path));
        if let Some(path) = &scene { presets.select_scene(path); }
        let slot = presets.current().clone();
        if let Some(path) = scene.or_else(|| slot.scene.clone()) {
            let values = slot.values.filter(|_| slot.scene.as_ref() == Some(&path));
            let _ = session.open_with(path, values);
        }
        if session.error.is_none() { session.error = failure; }
        Self { file, presets, changed: None, settings: false, setting_up: false, mic_peak: 0.0, send_name: None, listen: None }
    }

    /// Follow the authoritative session, whichever screen or command changed it.
    pub(super) fn follow(&mut self, session: &mut Session) {
        let Some(values) = session.home_values() else { return; };
        if session.running() {
            // Stop keeps showing, and the next start uses, what was last heard.
            session.set_start_values(values);
            self.send_name = session.output_name(RouteMix::Send);
        }
        let Some(path) = session.path() else { return; };
        if self.presets.remember(path, values) { self.changed = Some(Instant::now()); }
    }

    pub(super) fn save(&mut self, now: bool) -> Result<(), String> {
        if !self.changed.is_some_and(|changed| now || changed.elapsed() >= SAVE_DELAY) { return Ok(()); }
        self.changed = None;
        match &self.file {
            Some(path) => self.presets.write(path),
            None => Ok(()),
        }
    }

    /// Fast rise, slow fall, so the sentence below the meter does not flicker between words.
    pub(super) fn meter(&mut self, peak: Option<f32>) {
        self.mic_peak = peak.map_or(0.0, |peak| peak.max(self.mic_peak * 0.9));
    }
}

fn slider_db(position: f32) -> f32 {
    if position <= 0.0 { -96.0 } else { (LISTEN_FLOOR_DB * (1.0 - position / 100.0)).min(0.0) }
}

fn slider_position(db: f32) -> f32 { (100.0 * (1.0 - db / LISTEN_FLOOR_DB)).clamp(0.0, 100.0) }

fn mic_state(peak: f32) -> (f32, &'static str, u32) {
    let db = 20.0 * peak.log10();
    let fill = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    if db >= -1.0 { (fill, "너무 커요 · 마이크 볼륨을 줄이세요", DANGER) }
    else if db >= -40.0 { (fill, "잘 들어오고 있어요", GREEN) }
    else if db >= -90.0 { (fill, "말해 보세요", MUTED) }
    else { (0.0, "소리가 안 들어와요", DANGER) }
}

impl MixLive {
    pub(super) fn install_home_slider(&mut self, cx: &mut Context<Self>) {
        let db = self.home.presets.current().values.map_or(-12.0, |values| values.listen_db);
        let state = cx.new(|cx| SliderState::new(0.0..=100.0, 1.0, [slider_position(db)], cx));
        let subscription = cx.subscribe(&state, |this, _, event, cx| {
            let SliderEvent::Change(values) = event;
            let listen_db = slider_db(values[0]);
            this.change_home(|home| home.listen_db = listen_db, cx);
        });
        self.home.listen = Some((state, subscription));
    }

    /// A running route changes through the ordinary live controls; otherwise the next start does.
    fn change_home(&mut self, change: impl FnOnce(&mut HomeValues), cx: &mut Context<Self>) {
        if self.busy.is_none() && let Some(previous) = self.session.home_values() {
            let mut next = previous;
            change(&mut next);
            if self.session.running() {
                let route = |mix, enabled| LiveCommand::Route { source: RouteSource::Mic, mix, enabled };
                if next.send != previous.send { let _ = self.session.apply(route(RouteMix::Send, next.send)); }
                if next.listen != previous.listen { let _ = self.session.apply(route(RouteMix::Output, next.listen)); }
                if next.listen_db != previous.listen_db {
                    let _ = self.session.apply(LiveCommand::Gain { target: GainTarget::Monitor, db: next.listen_db });
                }
            } else {
                self.session.set_start_values(next);
            }
            self.home.follow(&mut self.session);
        }
        cx.notify();
    }

    pub(super) fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.home.settings = true;
        self.install_faders(cx);
        if !window.is_maximized() { window.resize(size(px(SETTINGS_SIZE.0), px(SETTINGS_SIZE.1))); }
        cx.notify();
    }

    pub(super) fn show_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_some() || self.picking { return; }
        self.home.settings = false;
        self.home.setting_up = false;
        self.install_home_slider(cx);
        if !window.is_maximized() { window.resize(home_size()); }
        cx.notify();
    }

    fn select_preset(&mut self, preset: Preset, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.picking || self.form.is_some() || preset == self.home.presets.selected { return; }
        self.home.follow(&mut self.session);
        self.home.presets.selected = preset;
        self.home.changed = Some(Instant::now());
        let slot = self.home.presets.current().clone();
        self.perform(Operation::OpenPreset { scene: slot.scene, values: slot.values, start: self.session.running() }, window, cx);
    }

    fn power(&self, cx: &Context<Self>) -> Div {
        let running = self.session.running();
        let (id, label, title, hint) = match self.busy {
            Some(status) => ("home-busy", status, status, "잠시만 기다려 주세요"),
            None if running => ("home-stop", "끄기", "켜짐", "누르면 꺼져요"),
            None if self.session.scene().is_some() => ("home-start", "켜기", "꺼짐", "누르면 켜져요"),
            None => ("home-setup", "처음 설정하기", "처음 설정하기", "마이크와 헤드폰을 고르세요"),
        };
        let circle = Button::new(id).accessibility_label(label)
            .size(px(128.)).flex_shrink_0().rounded_full().border_2()
            .flex().items_center().justify_center()
            .bg(rgb(if running { GREEN } else { RAISED }))
            .border_color(rgb(if running { GREEN } else { RAISED }))
            .text_color(rgb(if running { TEXT } else { MUTED }))
            .font_family(ICON_FONT).text_size(px(52.))
            .child(POWER_ICON)
            .hover(|style| style.opacity(0.88))
            .focus_visible(|style| style.border_color(rgb(TEXT)))
            .disabled(self.busy.is_some() || self.picking)
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.session.running() {
                    this.perform(Operation::Stop, window, cx);
                } else if this.session.scene().is_some() {
                    this.perform(Operation::Start, window, cx);
                } else {
                    this.home.setting_up = true;
                    this.show_settings(window, cx);
                    this.perform(Operation::Devices, window, cx);
                }
            }));
        div().flex().flex_col().items_center().gap_4().py_2()
            .child(circle)
            .child(div().flex().flex_col().items_center().gap_1()
                .child(div().text_xl().font_semibold().child(title))
                .child(div().text_color(rgb(MUTED)).child(hint)))
    }

    /// A settings-screen mute can silence a switched-on row; say so instead of changing it.
    fn muted_in_settings(&self, mix: RouteMix) -> bool {
        self.session.controls().is_some_and(|controls| {
            [MuteTarget::All, MuteTarget::Mic, mix.mute_target()].into_iter().any(|target| controls.is_muted(target))
        })
    }

    pub(super) fn home_screen(&self, cx: &Context<Self>) -> Div {
        let selected = self.home.presets.selected;
        let values = self.home.presets.current().values;
        let locked = self.busy.is_some() || self.session.scene().is_none();
        let mut page = div().size_full().flex().flex_col().gap_5().px_5().pb_5().pt_1().bg(rgb(BACKGROUND)).text_color(rgb(TEXT))
            .font_family(self.font).text_sm()
            .child(div().flex().items_center().justify_between()
                .child(div().text_2xl().font_bold().child("MixLive"))
                .child(Button::new("home-settings").accessibility_label("설정")
                    .size(px(36.)).rounded_full().border_2().border_color(rgb(SURFACE)).bg(rgb(SURFACE))
                    .flex().items_center().justify_center()
                    .text_color(rgb(ACCENT)).font_family(ICON_FONT).text_size(px(17.)).child(SETTINGS_ICON)
                    .hover(|style| style.opacity(0.85))
                    .focus_visible(|style| style.border_color(rgb(ACCENT)))
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.show_settings(window, cx)))))
            .child(self.power(cx));

        // One segmented control; the raised segment is the selection.
        let mut presets = div().flex().flex_shrink_0().p(px(3.)).rounded(px(11.)).bg(rgb(SURFACE));
        for preset in Preset::ALL {
            let active = preset == selected;
            presets = presets.child(button(("home-preset", preset as usize), preset.name(), false)
                .flex_1().h(px(34.)).rounded(px(8.))
                .accessibility_label(if active { format!("{} 선택됨", preset.name()) } else { preset.name().into() })
                .bg(rgb(if active { SELECTED } else { SURFACE }))
                .border_color(rgb(if active { SELECTED } else { SURFACE }))
                .text_color(rgb(if active { TEXT } else { MUTED }))
                .disabled(self.busy.is_some() || self.picking)
                .on_click(cx.listener(move |this, _, window, cx| this.select_preset(preset, window, cx))));
        }
        page = page.child(presets);

        if let Some(error) = &self.session.error {
            page = page.child(panel().p_4().gap_1().border_color(rgb(DANGER))
                .child(div().font_semibold().text_color(rgb(DANGER)).child(self.session.message.clone()))
                .child(div().text_xs().text_color(rgb(MUTED)).child(error.clone())));
        }

        let (fill, state, color) = if self.session.running() { mic_state(self.home.mic_peak) } else { (0.0, "꺼져 있어요", MUTED) };
        page = page.child(panel().p_4().gap_3()
            .child(div().flex().items_center().justify_between()
                .child(div().text_base().child("내 마이크"))
                .child(div().text_color(rgb(color)).child(state)))
            .child(div().h(px(6.)).w_full().rounded_full().bg(rgb(BORDER)).overflow_hidden()
                .child(div().h_full().w(relative(fill)).rounded_full().bg(rgb(color)))));

        let has_send = self.session.output_bindings().iter().any(|binding| binding.mix == RouteMix::Send);
        let sending = match (&self.home.send_name, locked || has_send) {
            (_, false) => "보낼 곳이 없어요 · 설정에서 고르세요".into(),
            _ if self.muted_in_settings(RouteMix::Send) => "설정에서 음소거되어 있어요".into(),
            (Some(name), _) => format!("보내는 곳: {name}"),
            (None, _) => "디스코드 같은 앱으로 내 목소리를 보내요".into(),
        };
        let listening = if self.muted_in_settings(RouteMix::Output) { "설정에서 음소거되어 있어요" }
            else { "헤드폰으로만 쓰세요 · 조금 늦게 들려요" };
        let row = |id: &'static str, label: &'static str, checked: bool, enabled: bool, set: fn(&mut HomeValues, bool)| {
            let owner = cx.entity();
            div().flex().items_center().justify_between()
                .child(div().text_base().child(label))
                .child(toggle(id, label, checked, false).disabled(!enabled).on_change(move |checked, _, _, cx| {
                    owner.update(cx, |this, cx| this.change_home(|values| set(values, checked), cx));
                }))
        };
        let mut controls = panel().px_4().py_1().child(div().flex().flex_col().gap_1().py_3()
            .child(row("home-send", "상대에게 보내기", values.is_some_and(|values| values.send) && (locked || has_send),
                !locked && has_send, |values, on| values.send = on))
            .child(div().text_xs().text_color(rgb(MUTED)).child(sending)));
        let mut listen = div().flex().flex_col().gap_1().py_3().border_t_1().border_color(rgb(BORDER))
            .child(row("home-listen", "내 귀로 듣기", values.is_some_and(|values| values.listen), !locked,
                |values, on| values.listen = on))
            .child(div().text_xs().text_color(rgb(MUTED)).child(listening));
        if let Some((state, _)) = &self.home.listen { listen = listen.child(slider("home-listen-level", "내 귀로 듣기 음량", state, cx)); }
        controls = controls.child(listen);
        page.child(controls)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listen_slider_reaches_silence_and_unity_and_keeps_its_position() {
        assert_eq!(slider_db(0.0), -96.0);
        assert_eq!(slider_db(100.0), 0.0);
        assert_eq!(slider_position(-96.0), 0.0);
        for position in [1.0, 50.0, 75.0, 100.0] {
            assert!((slider_position(slider_db(position)) - position).abs() < 1e-3);
        }
    }

    #[test]
    fn microphone_sentence_distinguishes_silence_room_noise_voice_and_clipping() {
        assert_eq!(mic_state(0.0).1, "소리가 안 들어와요");
        assert_eq!(mic_state(0.004).1, "말해 보세요");
        assert_eq!(mic_state(0.1).1, "잘 들어오고 있어요");
        assert_eq!(mic_state(1.0).2, DANGER);
    }
}
