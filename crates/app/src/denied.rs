//! What a page shows in place of its content when the role of the user does not allow it.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::theme::pal;
use crate::ui::{self, px};

pub struct Denied {
    /// The error of the cluster. `None` until it comes.
    details: Option<SharedString>,
    is_open: bool,
}

impl Denied {
    pub fn new(details: Option<SharedString>) -> Self {
        Self { details, is_open: false }
    }

    pub fn set_details(&mut self, details: SharedString, cx: &mut Context<Self>) {
        self.details = Some(details);
        cx.notify();
    }

    #[cfg(test)]
    pub fn details(&self) -> Option<&str> {
        self.details.as_deref()
    }
}

impl Render for Denied {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let head = div()
            .id("denied-details")
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .cursor_pointer()
            .role(Role::Button)
            .aria_label("Details")
            .aria_expanded(self.is_open)
            .on_click(cx.listener(|this, _, _, cx| {
                this.is_open = !this.is_open;
                cx.notify();
            }))
            .child(div().flex_1().child("Details"))
            .child(ui::material(if self.is_open { "keyboard_arrow_up" } else { "keyboard_arrow_down" }, ui::ICON_SMALL))
            .test_support();
        let details = self.is_open.then(|| {
            let text = self.details.clone().unwrap_or_else(|| "Loading ...".into());
            ui::selectable("denied-text", text).max_h(px(240.)).overflow_y_scroll().p(px(12.)).border_t_1().border_color(p.border_color).text_color(p.text_color_primary).test_support()
        });
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(16.))
            .p(px(24.))
            .text_color(p.text_color_secondary)
            .child(ui::material("lock", 70.))
            .child(div().text_size(px(20.)).text_color(p.text_color_accent).child("Access Denied"))
            .child(div().w_full().max_w(px(560.)).border_1().border_color(p.border_color).rounded(px(3.)).child(head).children(details))
    }
}
