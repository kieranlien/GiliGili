use super::*;
use crate::{LiveVisit, PlaybackSurface, shutdown};
use gpui_kit::{TestAppContext, TestDispatcher, component::Root};
use ui_core::{incognito::Incognito, services::CurrentSettings};

#[test]
fn player_chat_preserves_sidebar_replies_and_newer_drafts() {
    let mut cx = TestAppContext::build(TestDispatcher::new(0), None);
    cx.update(gpui_kit::init);
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        cx.set_global(Incognito::Off);
        let timer = shutdown::init(window, cx);
        let id = NonZeroU64::MIN;
        let live = cx.new(|cx| {
            LiveView::restore_with_snapshot(
                LiveVisit::Open(id),
                None,
                Default::default(),
                timer,
                window,
                cx,
            )
        });
        live.update(cx, |view, cx| {
            view.chat.session.reply =
                Some((DanmakuSender { uid: id, name: "观众".into() }, ReplyTo { uid: id, id: None }));
            view.chat
                .composer
                .update(cx, |input, cx| input.set_value("回复", window, cx));
            view.chat
                .player_input
                .update(cx, |input, cx| input.set_value("新草稿", window, cx));
            let sent = ChatPost::Player(" 旧草稿 ".into());
            assert!(matches!(
                sent.outgoing(),
                OutgoingDanmaku::Text { message: "旧草稿", reply: None }
            ));
            view.chat_sent(sent, window, cx);
            assert_eq!(view.chat.player_input.read(cx).value().as_ref(), "新草稿");
            view.chat_sent(ChatPost::Player("新草稿".into()), window, cx);
            assert!(view.chat.player_input.read(cx).value().is_empty());
            assert_eq!(view.chat.composer.read(cx).value().as_ref(), "回复");
            assert!(view.chat.session.reply.is_some());
        });
    });
}

fn live_window(cx: &mut TestAppContext) -> (Entity<LiveView>, &mut gpui_kit::VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Incognito::Off);
        cx.set_global(CurrentSettings(Default::default()));
    });
    let mut live = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        ui_kit::ui::theme::apply(&Default::default(), window, ".SystemUIFont", cx);
        let timer = shutdown::init(window, cx);
        let view = cx.new(|cx| {
            let mut view = LiveView::restore_with_snapshot(
                LiveVisit::Open(NonZeroU64::MIN),
                None,
                Default::default(),
                timer,
                window,
                cx,
            );
            view.surface = PlaybackSurface::Page;
            view.width = 1200.;
            view.height = 700.;
            view
        });
        live = Some(view.clone());
        Root::new(view, window, cx)
    });
    cx.run_until_parked();
    (live.unwrap(), cx)
}

#[test]
fn player_chat_switches_to_a_popup_and_restores_trigger_focus() {
    let mut cx = TestAppContext::build(TestDispatcher::new(0), None);
    let (live, cx) = live_window(&mut cx);
    cx.update(|window, cx| {
        live.update(cx, |view, cx| {
            assert!(view.chat.player_focus.scope.is_rendered(window));
            assert!(!view.chat.player_focus.trigger.is_rendered(window));
            view.width = 560.;
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        live.update(cx, |view, cx| {
            assert!(view.chat.player_focus.trigger.is_rendered(window));
            assert!(!view.chat.player_focus.scope.is_rendered(window));
            view.focus_player_chat(window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        live.update(cx, |view, cx| {
            assert!(view.chat.player_focus.scope.is_rendered(window));
            assert!(view.dismiss_player(window, cx));
            assert!(view.chat.player_focus.trigger.is_focused(window));
        });
    });
}

#[test]
fn virtual_chat_keeps_the_reading_position_when_old_messages_expire() {
    let mut timeline = ChatList::new();
    timeline.sync((0..300).collect());
    assert!(timeline.state.is_following_tail());
    timeline
        .state
        .scroll_to(gpui_kit::ListOffset { item_ix: 125, offset_in_item: px(5.) });
    timeline.sync((10..310).collect());
    let top = timeline.state.logical_scroll_top();
    assert_eq!(timeline.ids[top.item_ix], 125);
    assert_eq!(top.offset_in_item, px(5.));
    assert!(!timeline.state.is_following_tail());
    timeline.sync(vec![]);
    assert_eq!(timeline.state.item_count(), 0);
    assert!(timeline.state.is_following_tail());
}

#[test]
fn cached_live_chat_tracks_new_messages_and_clear() {
    let mut cx = TestAppContext::build(TestDispatcher::new(0), None);
    let (live, cx) = live_window(&mut cx);
    let rows = (0..300)
        .map(|id| LiveDanmaku {
            text: format!("消息 {id}"),
            sender: None,
            medal: None,
            image: None,
            emotes: Vec::new(),
            id: None,
            reply_to: None,
            report: None,
        })
        .collect::<Vec<_>>();
    cx.update(|_, cx| {
        live.update(cx, |view, cx| {
            view.messages = crate::messages::Messages::restore(NonZeroU64::MIN, &rows);
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        live.update(cx, |view, cx| {
            let list = &view.chat.timeline.state;
            assert_eq!(list.item_count(), rows.len());
            assert!(list.is_following_tail());
            assert!(list.scroll_px_offset_for_scrollbar().y < px(0.));
            list.scroll_to(gpui_kit::ListOffset { item_ix: 100, offset_in_item: px(0.) });
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        live.update(cx, |view, cx| {
            let list = &view.chat.timeline.state;
            assert!(list.bounds_for_item(100).is_some());
            assert!(list.bounds_for_item(200).is_none());
            assert!(!list.is_following_tail());
            view.clear_chat(cx);
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(live.read(cx).chat.timeline.state.item_count(), 0));
}

#[test]
fn exiting_theater_with_the_keyboard_restores_the_cursor() {
    let mut app = TestAppContext::build(TestDispatcher::new(0), None);
    let (live, cx) = live_window(&mut app);
    cx.update(|window, cx| {
        window.activate_window();
        live.update(cx, |view, cx| {
            if !view.is_theater(window) {
                view.toggle_theater(window, cx);
            }
            window.focus(&view.focus, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(live.read(cx).is_theater(window));
        cx.set_cursor_visibility(gpui_kit::CursorVisibility::HiddenUntilMouseMoves);
    });
    cx.simulate_keystrokes("t");
    cx.update(|window, cx| {
        assert!(!live.read(cx).is_theater(window));
        assert!(cx.is_cursor_visible());
    });
}
