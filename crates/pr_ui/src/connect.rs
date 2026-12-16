use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render};
use ui::{Modal, ModalFooter, ModalHeader, Section, prelude::*};
use ui_input::InputField;
use workspace::ModalView;
use zeroize::Zeroizing;

use crate::loader::Loader;

pub(super) struct ConnectModal {
    loader: Entity<Loader>,
    origin: SharedString,
    token: Entity<InputField>,
}

impl ConnectModal {
    pub fn new(
        loader: Entity<Loader>,
        origin: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            loader,
            origin,
            token: cx.new(|cx| InputField::new(window, cx, "Personal access token").masked(true)),
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let token = Zeroizing::new(self.token.read(cx).text(cx));
        if token.trim().is_empty() {
            self.token.update(cx, |input, cx| {
                input.set_error(Some("Enter a personal access token."), cx)
            });
            return;
        }
        self.token.update(cx, |input, cx| input.clear(window, cx));
        self.loader.update(cx, |loader, cx| {
            if loader
                .target
                .as_ref()
                .is_some_and(|target| target.origin == self.origin)
            {
                loader.refresh(Some(Zeroizing::new(token.trim().to_owned())), cx);
            }
        });
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for ConnectModal {}
impl ModalView for ConnectModal {}

impl Focusable for ConnectModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.token.focus_handle(cx)
    }
}

impl Render for ConnectModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("ConnectPullRequests")
            .w(rems(28.))
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .child(
                Modal::new("connect-pull-requests", None)
                    .header(
                        ModalHeader::new()
                            .headline("Connect to GitHub")
                            .show_dismiss_button(true),
                    )
                    .section(
                        Section::new()
                            .child(Label::new(self.origin.clone()))
                            .child(
                                Label::new(
                                    "Use a token with read access to pull requests on this host.",
                                )
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                            )
                            .child(self.token.clone()),
                    )
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("cancel", "Cancel")
                                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                                )
                                .child(
                                    Button::new("connect", "Connect")
                                        .style(ButtonStyle::Filled)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm(&menu::Confirm, window, cx)
                                        })),
                                ),
                        ),
                    ),
            )
    }
}
