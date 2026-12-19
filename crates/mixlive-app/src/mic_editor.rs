//! Live microphone endpoint/channel replacement. Vocal and mixer targets stay separate.
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, IntoElement,
    ParentElement, Render, Styled, Subscription, Window, div, rgb,
};
use gpui_deck::{InputState, SelectState, StyledExt as _};
use mixlive_audio_windows::{config::{AuxSource, MicSource}, devices::DeviceInfo};

use crate::{
    aux_editor::device_items,
    draft::microphone_source,
    form::{number_input, select_control, selected, text_input},
    ui::{DANGER, MUTED, button, panel},
};

const PLACEHOLDER: &str = "마이크 장치 선택";

pub enum MicEvent {
    Apply(MicSource),
    Refresh,
    Close,
}

pub struct MicEditor {
    current: MicSource,
    aux: Option<AuxSource>,
    devices: Vec<DeviceInfo>,
    input: Entity<SelectState>,
    channel: Entity<InputState>,
    busy: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<MicEvent> for MicEditor {}

impl MicEditor {
    pub fn new(current: MicSource, aux: Option<AuxSource>, devices: Vec<DeviceInfo>,
        window: &mut Window, cx: &mut Context<Self>) -> Self {
        let items = device_items(&devices, PLACEHOLDER, Some(&current.input));
        let input = cx.new(|cx| SelectState::new(items, cx).default_value(&current.input));
        let channel = text_input("실행 중 마이크 채널", &current.channel.to_string(), window, cx);
        let subscriptions = vec![
            cx.observe(&input, |_, _, cx| cx.notify()),
            cx.observe(&channel, |_, _, cx| cx.notify()),
        ];
        Self { current, aux, devices, input, channel, busy: false, _subscriptions: subscriptions }
    }

    fn source(&self, cx: &App) -> Result<MicSource, String> {
        microphone_source(selected(&self.input, cx).as_deref(), self.channel.read(cx).value().as_ref(),
            &self.devices, self.aux.as_ref())
    }

    /// Refresh availability without substituting another ID or losing the channel edit.
    pub fn set_devices(&mut self, devices: Vec<DeviceInfo>, window: &mut Window, cx: &mut Context<Self>) {
        let selected = selected(&self.input, cx);
        let items = device_items(&devices, PLACEHOLDER, selected.as_deref());
        self.devices = devices;
        self.input.update(cx, |state, cx| state.set_items(items, window, cx));
        cx.notify();
    }

    pub fn set_busy(&mut self, busy: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = busy;
        self.input.update(cx, |state, cx| state.set_disabled(busy, window, cx));
        self.channel.update(cx, |state, cx| state.set_disabled(busy, cx));
        cx.notify();
    }

    /// Acknowledged bindings update the current label, not an unapplied draft.
    pub fn set_current(&mut self, current: MicSource, aux: Option<AuxSource>, cx: &mut Context<Self>) {
        self.current = current;
        self.aux = aux;
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        if self.busy { return; }
        if let Ok(source) = self.source(cx)
            && source != self.current {
            cx.emit(MicEvent::Apply(source));
        }
    }
}

impl Render for MicEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let draft = self.source(cx);
        let can_apply = draft.as_ref().is_ok_and(|source| source != &self.current);
        let chosen = selected(&self.input, cx);
        let device = chosen.as_ref().and_then(|id| self.devices.iter().find(|device| device.id == *id));
        panel().gap_4()
            .child(div().flex().flex_wrap().items_center().justify_between().gap_3()
                .child(div().font_semibold().child("실행 중 마이크 변경"))
                .child(div().flex().flex_wrap().gap_2()
                    .child(button("refresh-live-mic", "장치 목록 새로고침", false).disabled(self.busy)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(MicEvent::Refresh))))
                    .child(button("apply-live-mic", "마이크 적용", true).disabled(self.busy || !can_apply)
                        .on_click(cx.listener(|this, _, _, cx| this.apply(cx))))
                    .child(button("close-live-mic", "마이크 변경 닫기", false).disabled(self.busy)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(MicEvent::Close))))))
            .child(div().text_xs().text_color(rgb(MUTED)).whitespace_normal()
                .child(format!("현재 적용 · {} · 채널 {}", self.current.input, self.current.channel)))
            .child(select_control("live-mic-input", "실행 중 마이크 장치", &self.input, Some(&self.devices), window, cx))
            .children(device.and_then(|device| device.config.as_ref().ok()).map(|config| {
                div().text_xs().text_color(rgb(MUTED)).child(format!(
                    "{}채널 · {} Hz · {}", config.channels, config.sample_rate, config.sample_format))
            }))
            .child(div().flex().flex_col().gap_2()
                .child(div().text_sm().font_semibold().child("사용 채널"))
                .child(number_input("live-mic-channel", &self.channel, window, cx)))
            .children(draft.err().map(|error| div().text_sm().text_color(rgb(DANGER)).child(error)))
            .child(div().text_xs().text_color(rgb(MUTED))
                .child("새 마이크에서 소리가 들어오기 시작한 뒤에 바꿉니다. 실패하면 지금 마이크를 계속 사용합니다. 시작할 때와 샘플레이트(Hz)가 다른 마이크는 정지 후 선택하세요."))
            .child(div().text_xs().text_color(rgb(MUTED))
                .child("보컬·믹서 설정은 유지하지만 마이크마다 입력 크기가 달라 소리가 커질 수 있습니다. 정지 후 새 Scene 저장으로 보존할 수 있습니다."))
    }
}
