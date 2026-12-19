use app_core::{
    RequestError,
    segments::{Action, Behavior, Category, SegmentSpec},
};
use gpui_kit::{
    Context, Div, Entity, Window,
    base::input::InputState,
    component::{
        Disableable,
        button::{Button, ButtonVariants},
        input::Input,
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, rems, rgb,
};

use crate::{
    Progress,
    seek::{format_time, parse_time},
};
use ui_kit::ui;

use super::{DetailView, Playback, Write, buttons, describe_time};

pub(super) struct Draft {
    id: usize,
    category: Category,
    action: Action,
    start: Entity<InputState>,
    end: Entity<InputState>,
}

#[derive(Clone, Copy)]
enum Boundary {
    Start,
    End,
}

#[derive(Clone, Copy)]
enum Fill {
    Current,
    Beginning,
    End,
}

impl DetailView {
    pub(super) fn segment_editor(&self, duration: f64, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                ui::nested_vertical_scroll(div().id("segment-drafts"))
                    .max_h(rems(19.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(
                        self.segments
                            .panel
                            .drafts
                            .iter()
                            .enumerate()
                            .map(|(index, draft)| self.draft_row(index, draft, duration, cx)),
                    ),
            )
            .child(
                buttons()
                    .child(
                        Button::new("add-segment-draft").outline().label("添加片段").on_click(
                            cx.listener(|view, _, window, cx| view.add_segment_draft(window, cx)),
                        ),
                    )
                    .child(
                        Button::new("review-segment-draft")
                            .primary()
                            .label("检查并提交")
                            .on_click(
                                cx.listener(move |view, _, _, cx| view.review_segments(duration, cx)),
                            ),
                    )
                    .when(self.previewing_segment(), |row| {
                        row.child(
                            Button::new("stop-segment-preview")
                                .outline()
                                .label("停止预览")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.cancel_segment_preview();
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new("leave-segment-editor")
                            .outline()
                            .label("返回列表")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.cancel_segment_preview();
                                view.segments.panel.editor = false;
                                view.segments.panel.feedback = None;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn draft_row(
        &self,
        index: usize,
        draft: &Draft,
        duration: f64,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let id = draft.id;
        let view = cx.weak_entity();
        let category = draft.category;
        let action = draft.action;
        let category_button = Button::new("draft-category")
            .outline()
            .label(category.label())
            .accessibility_label("片段类别")
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |mut menu, _, _| {
                for category in Category::ALL {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(category.label()).on_click(move |_, _, cx| {
                        let _ = view.update(cx, |view, cx| {
                            if let Some(draft) =
                                view.segments.panel.drafts.iter_mut().find(|draft| draft.id == id)
                            {
                                draft.category = category;
                                if !category.actions().contains(&draft.action) {
                                    draft.action = category.actions()[0];
                                }
                                cx.notify();
                            }
                        });
                    }));
                }
                menu.max_h(px(224.)).scrollable(true)
            });
        let view = cx.weak_entity();
        let action_button = Button::new("draft-action")
            .outline()
            .label(action.label())
            .accessibility_label("片段行为")
            .disabled(category.actions().len() == 1)
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |mut menu, _, _| {
                for &action in category.actions() {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(action.label()).on_click(move |_, _, cx| {
                        let _ = view.update(cx, |view, cx| {
                            if let Some(draft) =
                                view.segments.panel.drafts.iter_mut().find(|draft| draft.id == id)
                                && draft.category.actions().contains(&action)
                            {
                                draft.action = action;
                                cx.notify();
                            }
                        });
                    }));
                }
                menu
            });

        div()
            .id(("segment-draft", id))
            .p_2()
            .rounded_md()
            .bg(rgb(self.palette.player().background))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                buttons()
                    .child(div().text_sm().child(format!("片段 {}", index + 1)))
                    .child(category_button)
                    .child(action_button)
                    .child(Button::new("preview-draft").outline().label("预览片段").on_click(
                        cx.listener(move |view, _, _, cx| view.preview_draft(id, duration, cx)),
                    ))
                    .child(
                        Button::new("remove-draft")
                            .outline()
                            .label("移除")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.cancel_segment_preview();
                                view.segments.panel.drafts.retain(|draft| draft.id != id);
                                cx.notify();
                            })),
                    ),
            )
            .when(action == Action::Full, |row| {
                row.child(div().text_sm().child(describe_time(Behavior::Full, duration)))
            })
            .when(action != Action::Full, |row| {
                row.child(self.draft_time(draft, Boundary::Start, cx))
            })
            .when(matches!(action, Action::Skip | Action::Mute), |row| {
                row.child(self.draft_time(draft, Boundary::End, cx))
            })
    }

    fn draft_time(&self, draft: &Draft, boundary: Boundary, cx: &Context<Self>) -> impl IntoElement {
        let (field, label, input) = match boundary {
            Boundary::Start => ("start", "开始时间", &draft.start),
            Boundary::End => ("end", "结束时间", &draft.end),
        };
        let id = draft.id;
        buttons()
            .id(field)
            .child(div().text_sm().child(label))
            .child(
                Input::new(input)
                    .w(rems(7.))
                    .accessibility_id(format!("segment-{id}-{field}")),
            )
            .children(
                [
                    ("当前位置", Fill::Current),
                    ("视频开头", Fill::Beginning),
                    ("视频结尾", Fill::End),
                ]
                .map(|(text, fill)| {
                    Button::new(text)
                        .outline()
                        .label(text)
                        .accessibility_label(format!("{label} · {text}"))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.fill_draft_time(id, boundary, fill, window, cx);
                        }))
                }),
            )
    }

    pub(super) fn add_segment_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = &mut self.segments.panel;
        let id = panel.next_draft;
        panel.next_draft += 1;
        let position = match &self.playback {
            Playback::Active { status, .. } => status
                .confirmed_position
                .map(|position| position.as_secs_f64())
                .unwrap_or_default(),
            _ => 0.,
        };
        let time = format_time(position);
        let start = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("秒或 分:秒");
            state.set_value(time.clone(), window, cx);
            state
        });
        let end = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("秒或 分:秒");
            state.set_value(time, window, cx);
            state
        });
        panel.drafts.push(Draft {
            id,
            category: Category::Sponsor,
            action: Action::Skip,
            start,
            end,
        });
        cx.notify();
    }

    fn fill_draft_time(
        &mut self,
        id: usize,
        boundary: Boundary,
        fill: Fill,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Playback::Active { status, progress, .. } = &self.playback else {
            return;
        };
        let value = match fill {
            Fill::Beginning => 0.,
            Fill::End => status.duration,
            Fill::Current => {
                if !matches!(progress, Progress::Following) || status.confirmed_position.is_none() {
                    self.segments.panel.feedback =
                        Some(RequestError::Unavailable("请等待播放位置确认后再填入当前位置。".into()));
                    cx.notify();
                    return;
                }
                status.position
            }
        };
        let Some(draft) = self.segments.panel.drafts.iter().find(|draft| draft.id == id) else {
            return;
        };
        let input = match boundary {
            Boundary::Start => &draft.start,
            Boundary::End => &draft.end,
        };
        input.update(cx, |input, cx| input.set_value(format_time(value), window, cx));
        self.segments.panel.feedback = None;
        cx.notify();
    }

    fn preview_draft(&mut self, id: usize, duration: f64, cx: &mut Context<Self>) {
        let Some(index) = self.segments.panel.drafts.iter().position(|draft| draft.id == id) else {
            return;
        };
        let spec = match self.segments.panel.drafts[index].spec(index, duration, cx) {
            Ok(spec) => spec,
            Err(error) => {
                self.segments.panel.feedback = Some(error);
                cx.notify();
                return;
            }
        };
        let behavior = spec.behavior();
        let [mut start, mut end] = behavior.times(duration);
        match behavior {
            Behavior::Poi(point) => {
                start = (point - 1.).max(0.);
                end = (point + 2.).min(duration);
            }
            Behavior::Full => end = duration.min(5.),
            _ => {}
        }
        self.segments.panel.feedback = None;
        self.preview_segment(start, end);
        cx.notify();
    }

    fn review_segments(&mut self, duration: f64, cx: &mut Context<Self>) {
        self.cancel_segment_preview();
        let panel = &mut self.segments.panel;
        let checked = panel
            .drafts
            .iter()
            .enumerate()
            .map(|(index, draft)| draft.spec(index, duration, cx))
            .collect::<Result<Vec<_>, _>>();
        match checked {
            Ok(segments) if !segments.is_empty() => {
                panel.feedback = None;
                panel.confirmation = Some(Write::Submit(segments));
            }
            Ok(_) => panel.feedback = Some(RequestError::Unavailable("请先添加要提交的片段。".into())),
            Err(error) => panel.feedback = Some(error),
        }
        cx.notify();
    }
}

impl Draft {
    fn spec(
        &self,
        index: usize,
        duration: f64,
        cx: &Context<DetailView>,
    ) -> Result<SegmentSpec, RequestError> {
        let time = |input: &Entity<InputState>| {
            parse_time(&input.read(cx).value())
                .filter(|seconds| *seconds <= duration || (*seconds - duration).abs() <= 0.0005)
                .map(|seconds| seconds.min(duration))
        };
        let start = if self.action == Action::Full {
            Some(0.)
        } else {
            time(&self.start)
        };
        let end = match self.action {
            Action::Full | Action::Poi => start,
            Action::Skip | Action::Mute => time(&self.end),
        };
        start
            .zip(end)
            .and_then(|(start, end)| SegmentSpec::new(self.category, self.action, [start, end]))
            .ok_or_else(|| {
                RequestError::Unavailable(format!("请检查片段 {} 的起止时间及行为。", index + 1))
            })
    }
}
