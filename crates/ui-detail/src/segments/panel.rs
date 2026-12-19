mod editor;

use app_core::{
    RequestError,
    segments::{Behavior, Category, Policy, SegmentSpec, Vote},
};
use gpui_kit::{
    Context, Div, Task, Window,
    component::{
        Disableable, Selectable, WindowExt,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, rems, rgb,
};

use super::{Clip, DetailView, Playback};
use crate::{chrome::ControlPanel, seek::format_time};
use ui_kit::ui;
use editor::Draft;

#[derive(Default)]
pub(super) struct Panel {
    editor: bool,
    drafts: Vec<Draft>,
    next_draft: usize,
    confirmation: Option<Write>,
    pending: Option<Task<()>>,
    feedback: Option<RequestError>,
}

impl Panel {}

enum Write {
    Vote { uuid: String, vote: Vote, detail: String },
    Submit(Vec<SegmentSpec>),
}

impl Write {
    fn label(&self) -> &'static str {
        match self {
            Self::Vote { vote: Vote::Category(_), .. } => "确认更改类别",
            Self::Vote { .. } => "确认投票",
            Self::Submit(_) => "确认提交",
        }
    }
}

impl DetailView {
    pub(crate) fn segment_panel_open(&self) -> bool {
        self.control_menu.active() == Some(ControlPanel::Segments)
    }

    pub(super) fn editing_segments(&self) -> bool {
        self.segment_panel_open() && self.segments.panel.editor
    }

    pub(crate) fn close_segment_panel(&mut self) {
        self.segments.panel.confirmation = None;
        self.cancel_segment_preview();
    }

    pub(crate) fn segments_button(&self, cx: &Context<Self>) -> Option<Button> {
        if !self.segments.community_enabled()
            && !self
                .segments
                .clips
                .pgc
                .iter()
                .any(|clip| self.segments.prefs.for_pgc(clip.kind) != Policy::Disabled)
            || self.segments.video.is_none()
        {
            return None;
        }
        let open = self.segment_panel_open();
        Some(
            Button::new("sponsor-block-segments")
                .outline()
                .label("空降片段")
                .accessibility_label("空降片段")
                .on_click(cx.listener(|view, _, window, cx| {
                    if view.segment_panel_open() {
                        view.close_control_panel();
                    } else {
                        view.control_menu.replace_content(ControlPanel::Segments);
                        if view.editing_segments() {
                            view.release_segment_effects();
                        }
                    }
                    view.show_controls(window, cx);
                    cx.notify();
                }))
                .selected(open),
        )
    }

    pub(crate) fn manual_segment_button(&self, cx: &Context<Self>) -> Option<Button> {
        let label = match self.manual_segment()? {
            Behavior::Skip(_) => "跳过片段",
            Behavior::Mute(_) => "静音片段",
            _ => return None,
        };
        Some(
            Button::new("sponsor-block-manual")
                .primary()
                .label(label)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.close_control_panel();
                    view.use_manual_segment();
                    window.focus(&view.focus, cx);
                    cx.notify();
                })),
        )
    }

    pub(crate) fn segment_panel(&self, cx: &Context<Self>) -> Option<Div> {
        let Playback::Active { status, .. } = &self.playback else {
            return None;
        };
        if !self.segment_panel_open() || status.duration <= 0. {
            return None;
        }
        let panel = &self.segments.panel;
        let title = if panel.editor {
            "提交片段"
        } else {
            "空降片段"
        };
        let mut layout = div()
            .px_4()
            .py_3()
            .flex()
            .flex_col()
            .gap_2()
            .border_t_1()
            .border_color(rgb(self.palette.player().border))
            .child(
                buttons()
                    .justify_between()
                    .child(div().text_sm().font_weight(gpui_kit::FontWeight::SEMIBOLD).child(title))
                    .child(
                        Button::new("close-segment-panel")
                            .outline()
                            .label("关闭")
                            .accessibility_label("关闭空降片段")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_control_panel();
                                view.show_controls(window, cx);
                                window.focus(&view.focus, cx);
                                cx.notify();
                            })),
                    ),
            );

        if panel.pending.is_some() {
            layout = layout.child(div().text_sm().child("正在发送…"));
        }
        if let Some(error) = &panel.feedback {
            layout = layout.child(
                div()
                    .text_sm()
                    .text_color(rgb(self.palette.player().accent))
                    .child(error.to_string()),
            );
        }
        if let Some(confirmation) = &panel.confirmation {
            layout = layout.child(self.segment_confirmation(confirmation, status.duration, cx));
        } else if panel.pending.is_none() {
            layout = layout.child(if panel.editor {
                self.segment_editor(status.duration, cx)
            } else {
                self.segment_list(status.duration, cx)
            });
        }
        Some(layout)
    }

    fn segment_list(&self, duration: f64, cx: &Context<Self>) -> Div {
        let notice = self.segment_notice(cx);
        let enabled = self.segments.community_enabled()
            && !matches!(notice, Some(ui_core::sponsor::Notice::NotConfigured));
        let clips = self
            .segments
            .clips
            .visible(&self.segments.prefs, duration)
            .collect::<Vec<_>>();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(enabled, |panel| {
                panel.child(
                    buttons()
                        .child(
                            Button::new("refresh-segments")
                                .outline()
                                .label("刷新片段")
                                .disabled(self.segments.request.is_some())
                                .on_click(cx.listener(|view, _, _, cx| view.fetch_segments(true, cx))),
                        )
                        .child(Button::new("submit-segments").outline().label("提交片段").on_click(
                            cx.listener(|view, _, window, cx| {
                                view.segments.panel.editor = true;
                                view.segments.panel.feedback = None;
                                view.release_segment_effects();
                                if view.segments.panel.drafts.is_empty() {
                                    view.add_segment_draft(window, cx);
                                }
                                cx.notify();
                            }),
                        )),
                )
            })
            .children(
                self.segments
                    .request
                    .as_ref()
                    .map(|_| div().text_sm().child("正在加载片段…")),
            )
            .children(notice.map(|notice| {
                div()
                    .text_sm()
                    .text_color(rgb(self.palette.player().warning.ink))
                    .child(notice.message())
            }))
            .children(self.segments.error.as_ref().filter(|_| notice.is_none()).map(|error| {
                div()
                    .text_sm()
                    .text_color(rgb(self.palette.player().accent))
                    .child(error.to_string())
            }))
            .when(
                clips.is_empty()
                    && self.segments.request.is_none()
                    && self.segments.error.is_none()
                    && notice.is_none(),
                |panel| {
                    panel.child(
                        div()
                            .text_sm()
                            .text_color(rgb(self.palette.player().muted))
                            .child("当前分 P 没有可显示的片段。"),
                    )
                },
            )
            .child(
                ui::nested_vertical_scroll(div().id("segment-list"))
                    .max_h(rems(16.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(clips.into_iter().enumerate().map(|(index, (clip, behavior, _))| {
                        self.segment_row(index, clip, behavior, duration, cx)
                    })),
            )
    }

    fn segment_row(
        &self,
        index: usize,
        clip: Clip<'_>,
        behavior: Behavior,
        duration: f64,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let label = clip.label();
        let time = describe_time(behavior, duration);
        let community = match clip {
            Clip::Community(record) => Some(record),
            Clip::Pgc(_) => None,
        };
        div()
            .id(("segment-row", index))
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_2()
            .rounded_md()
            .bg(rgb(self.palette.player().background))
            .child(
                div()
                    .text_sm()
                    .child(format!("{time} · {label} · {}", behavior.action().label())),
            )
            .children(
                community
                    .and_then(|segment| segment.description.as_ref())
                    .map(|description| {
                        div()
                            .text_sm()
                            .text_color(rgb(self.palette.player().muted))
                            .child(description.clone())
                    }),
            )
            .child(
                buttons()
                    .when(behavior != Behavior::Full, |row| {
                        let target = behavior.times(duration)[0];
                        let text = if matches!(behavior, Behavior::Poi(_)) {
                            "跳到精彩时刻"
                        } else {
                            "跳到起点"
                        };
                        row.child(Button::new("locate-segment").outline().label(text).on_click(
                            cx.listener(move |view, _, window, cx| {
                                view.seek_to(target);
                                window.focus(&view.focus, cx);
                                cx.notify();
                            }),
                        ))
                    })
                    .when_some(
                        community.and_then(|segment| {
                            segment.uuid.as_ref().map(|id| (segment.spec.category(), id))
                        }),
                        |row, (category, uuid)| {
                            let action = behavior.action();
                            let choices = Category::ALL
                                .into_iter()
                                .filter(move |choice| {
                                    *choice != category && choice.actions().contains(&action)
                                })
                                .collect::<Vec<_>>();
                            let row = row.children([("赞成", Vote::Up), ("反对", Vote::Down)].map(
                                |(text, vote)| {
                                    let uuid = uuid.clone();
                                    let detail = format!("{text} · {label} · {time}");
                                    Button::new(text).outline().label(text).on_click(cx.listener(
                                        move |view, _, _, cx| {
                                            view.review_vote(uuid.clone(), vote, detail.clone());
                                            cx.notify();
                                        },
                                    ))
                                },
                            ));
                            if choices.is_empty() {
                                return row;
                            }
                            let view = cx.weak_entity();
                            let uuid = uuid.clone();
                            row.child(
                                Button::new("change-segment-category")
                                    .outline()
                                    .label("更改类别")
                                    .dropdown_menu_with_anchor(
                                        gpui_kit::Anchor::TopCenter,
                                        move |mut menu, _, _| {
                                            for &choice in &choices {
                                                let view = view.clone();
                                                let uuid = uuid.clone();
                                                let detail =
                                                    format!("{time} · {label} → {}", choice.label());
                                                menu = menu.item(
                                                    PopupMenuItem::new(choice.label()).on_click(
                                                        move |_, _, cx| {
                                                            let _ = view.update(cx, |view, cx| {
                                                                view.review_vote(
                                                                    uuid.clone(),
                                                                    Vote::Category(choice),
                                                                    detail.clone(),
                                                                );
                                                                cx.notify();
                                                            });
                                                        },
                                                    ),
                                                );
                                            }
                                            menu.max_h(px(224.)).scrollable(true)
                                        },
                                    ),
                            )
                        },
                    ),
            )
    }

    fn review_vote(&mut self, uuid: String, vote: Vote, detail: String) {
        self.segments.panel.feedback = None;
        self.segments.panel.confirmation = Some(Write::Vote { uuid, vote, detail });
    }

    fn segment_confirmation(&self, write: &Write, duration: f64, cx: &Context<Self>) -> Div {
        let content = match write {
            Write::Vote { detail, .. } => vec![detail.clone()],
            Write::Submit(segments) => segments
                .iter()
                .map(|spec| {
                    let timing = describe_time(spec.behavior(), duration);
                    format!(
                        "{timing} · {} · {}",
                        spec.category().label(),
                        spec.behavior().action().label()
                    )
                })
                .collect(),
        };
        let back = match write {
            Write::Vote { .. } => "取消",
            Write::Submit(_) => "返回编辑",
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                ui::nested_vertical_scroll(div().id("segment-review-items"))
                    .max_h(rems(12.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(content.into_iter().map(|item| div().text_sm().child(item))),
            )
            .child(
                buttons()
                    .child(
                        Button::new("confirm-segment-write")
                            .primary()
                            .label(write.label())
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.send_segment_write(duration, window, cx)
                            })),
                    )
                    .child(Button::new("cancel-segment-write").outline().label(back).on_click(
                        cx.listener(|view, _, _, cx| {
                            view.segments.panel.confirmation = None;
                            cx.notify();
                        }),
                    )),
            )
    }

    fn send_segment_write(&mut self, duration: f64, window: &Window, cx: &mut Context<Self>) {
        if self.segments.panel.pending.is_some() || !self.segments.community_enabled() {
            return;
        }
        let Some(video) = self.segments.video.clone() else {
            return;
        };
        let panel = &mut self.segments.panel;
        let Some(write) = panel.confirmation.take() else {
            return;
        };
        let (server, user_id) =
            (self.segments.prefs.server.clone(), self.segments.prefs.user_id.clone());
        let api = self.api.clone();
        let target = video.clone();
        let submission = matches!(write, Write::Submit(_));
        panel.pending = Some(cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match write {
                        Write::Vote { uuid, vote, .. } => api
                            .segments()
                            .vote_segment(&server, &user_id, &uuid, vote)
                            .map(|()| "已发送投票。"),
                        Write::Submit(segments) => api
                            .segments()
                            .submit_segments(
                                &server,
                                &user_id,
                                &video.bvid,
                                video.cid,
                                duration,
                                &segments,
                            )
                            .map(|()| "已提交片段。"),
                    }
                })
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view.segments.video.as_ref() != Some(&target) {
                    return;
                }
                view.segments.panel.pending = None;
                match result {
                    Ok(message) => {
                        view.segments.panel.feedback = None;
                        if submission {
                            view.segments.panel.drafts.clear();
                            view.segments.panel.editor = false;
                        }
                        view.fetch_segments(true, cx);
                        window.push_notification(message, cx);
                    }
                    Err(error) => view.segments.panel.feedback = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

fn buttons() -> Div {
    div().flex().flex_wrap().items_center().gap_2()
}

fn describe_time(behavior: Behavior, duration: f64) -> String {
    let [start, end] = behavior.times(duration);
    if matches!(behavior, Behavior::Poi(_)) {
        format_time(start)
    } else {
        format!("{}–{}", format_time(start), format_time(end))
    }
}
