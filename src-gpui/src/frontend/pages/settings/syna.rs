//! Syna desktop display reporter: the switch, the UDP listener's state with
//! the last display that asked, and the pairing token.
use super::super::section_rail::SectionCard;
use super::*;
use crate::frontend::widgets::ButtonExt;

impl Desktop {
    pub(super) fn syna_cards(
        &mut self,
        cards: &mut Vec<SectionCard>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let p = self.nav.palette;
        let on = self.held.settings.syna_report;
        let switch = self.setting_toggle(
            "synaReport",
            "settings.syna.title",
            on,
            |enabled| crate::app_command::AppCommand::SetSynaReport { enabled },
            window,
            cx,
        );
        cards.push(SectionCard::new(
            self.setting(
                "synaReport",
                self.glyph("DisplayIcon"),
                label("settings.syna.title"),
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .child(label("settings.syna.desc"))
                        .child(div().text_color(p.faint).child(label("settings.syna.note")))
                        .into_any_element(),
                ),
                None,
                vec![switch],
            ),
            [
                label("settings.syna.title"),
                label("settings.syna.desc"),
                label("settings.syna.note"),
            ],
        ));
        cards.push(self.syna_status_card(on).folded("synaStatus", on));
        cards.push(self.syna_token_card(cx).folded("synaToken", on));
    }

    fn syna_status_card(&self, on: bool) -> SectionCard {
        let status = self.held.syna_status.get();
        let failure = status.and_then(|s| s.failure).filter(|_| on);
        let listening = status.is_some_and(|s| s.listening);
        let (state, tone) = if !self.held.syna_status.came() {
            ("settings.syna.state.checking", "busy")
        } else if !on {
            ("settings.syna.state.off", "off")
        } else if listening {
            ("settings.syna.state.on", "ok")
        } else if failure.is_some() {
            ("settings.syna.state.failed", "warn")
        } else {
            ("settings.syna.state.checking", "busy")
        };
        let said = match status.and_then(|s| s.last_seen_ms) {
            Some(at) => {
                let device = status
                    .and_then(|s| s.last_peer.clone())
                    .unwrap_or_else(|| label("settings.syna.status.unknownDevice"));
                tr!(
                    "settings.syna.status.last",
                    device = device,
                    time = short_time(at)
                )
            }
            None if on => label("settings.syna.status.waiting"),
            None => label("settings.syna.status.off"),
        };
        SectionCard::new(
            self.setting(
                "synaStatus",
                self.glyph("PulseIcon"),
                label("settings.syna.status.title"),
                Some(said.clone().into_any_element()),
                failure.map(|code| {
                    tr!("settings.syna.status.failed", code = code.to_string()).into_any_element()
                }),
                vec![self.state_pill(label(state), tone)],
            ),
            [label("settings.syna.status.title"), said, label(state)],
        )
    }

    fn syna_token_card(&self, cx: &mut Context<Self>) -> SectionCard {
        let token = self.held.settings.syna_pairing_token.clone();
        let shown = if token.is_empty() {
            label("settings.syna.token.empty")
        } else {
            token.clone()
        };
        let copy_token = token.clone();
        let copy = self
            .btn(
                "syna-copy-token",
                label("settings.syna.token.copy"),
                Some("CopyIcon"),
                Tone::Plain,
            )
            .inert(token.is_empty())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.copy_text(copy_token.clone(), label("settings.syna.token.what"), cx);
                cx.notify();
            }))
            .into_any_element();
        let p = self.nav.palette;
        let body = div()
            .px(px(10.))
            .py(px(8.))
            .border_1()
            .border_color(p.stroke)
            .rounded(px(6.))
            .bg(p.layer_strong)
            .text_size(theme::font(12.))
            .text_color(p.ink)
            .font_family(theme::mono_font())
            .child(shown.clone())
            .into_any_element();
        SectionCard::new(
            self.setting_card(
                "synaToken",
                self.glyph("LockIcon"),
                label("settings.syna.token.title"),
                Some(label("settings.syna.token.desc").into_any_element()),
                None,
                vec![copy],
                Some(body),
            ),
            [
                label("settings.syna.token.title"),
                label("settings.syna.token.desc"),
                shown,
            ],
        )
    }
}
