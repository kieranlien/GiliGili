use media_core::playlist::{EndBehavior, Order, Playlist};

#[test]
fn rejects_an_invalid_start_or_selection() {
    assert!(Playlist::<&str>::new(vec![], 0, Order::Forward).is_none());
    assert!(Playlist::new(vec!["one"], 1, Order::Reverse).is_none());

    let mut playlist = Playlist::new(vec!["one", "two", "three"], 1, Order::Reverse).unwrap();
    assert_eq!(playlist.entries(), &["one", "two", "three"]);
    assert_eq!(playlist.current_index(), 1);
    assert_eq!(playlist.select(3), None);
    assert_eq!(playlist.current(), &"two");
    assert_eq!(playlist.select(0), Some(&"one"));
    assert_eq!(playlist.current_index(), 0);
}

#[test]
fn moves_in_play_order_and_holds_at_both_bounds() {
    for (order, first, last) in [(Order::Forward, 0, 2), (Order::Reverse, 2, 0)] {
        let mut playlist = Playlist::new(vec![0, 1, 2], first, order).unwrap();

        assert_eq!(playlist.previous_item(), None);
        assert_eq!(playlist.current_index(), first);
        assert_eq!(playlist.next_item(), Some(&1));
        assert_eq!(playlist.next_item(), Some(&last));
        assert_eq!(playlist.next_item(), None);
        assert_eq!(playlist.current_index(), last);
        assert_eq!(playlist.previous_item(), Some(&1));
        assert_eq!(playlist.previous_item(), Some(&first));
    }
}

#[test]
fn applies_finish_behavior_in_both_orders() {
    for (order, first, last) in [(Order::Forward, 0, 2), (Order::Reverse, 2, 0)] {
        let mut playlist = Playlist::new(vec![0, 1, 2], 1, order).unwrap();

        assert_eq!(playlist.finished_index(EndBehavior::Stop), None);
        assert_eq!(playlist.finished_index(EndBehavior::RepeatCurrent), Some(1));
        assert_eq!(playlist.finished_index(EndBehavior::Advance), Some(last));
        assert_eq!(playlist.current_index(), 1);
        assert_eq!(playlist.on_finished(EndBehavior::Stop), None);
        assert_eq!(playlist.current_index(), 1);
        assert_eq!(playlist.on_finished(EndBehavior::RepeatCurrent), Some(&1));
        assert_eq!(playlist.current_index(), 1);
        assert_eq!(playlist.on_finished(EndBehavior::Advance), Some(&last));
        assert_eq!(playlist.on_finished(EndBehavior::Advance), None);
        assert_eq!(playlist.current_index(), last);
        assert_eq!(playlist.finished_index(EndBehavior::RepeatList), Some(first));
        assert_eq!(playlist.current_index(), last);
        assert_eq!(playlist.on_finished(EndBehavior::RepeatList), Some(&first));
        assert_eq!(playlist.on_finished(EndBehavior::RepeatList), Some(&1));
    }
}

#[test]
fn repeats_a_single_entry_without_moving_past_it() {
    for order in [Order::Forward, Order::Reverse, Order::Shuffle] {
        let mut playlist = Playlist::single("only", order);

        assert_eq!(playlist.order(), order);
        assert_eq!(playlist.next_item(), None);
        assert_eq!(playlist.previous_item(), None);
        assert_eq!(playlist.on_finished(EndBehavior::Stop), None);
        assert_eq!(playlist.on_finished(EndBehavior::Advance), None);
        assert_eq!(playlist.on_finished(EndBehavior::RepeatCurrent), Some(&"only"));
        assert_eq!(playlist.on_finished(EndBehavior::RepeatList), Some(&"only"));
        assert_eq!(playlist.current_index(), 0);
    }
}

#[test]
fn changing_order_keeps_the_selection_and_related_follows_the_list_before_stopping() {
    let mut playlist = Playlist::new(vec![0, 1, 2, 3], 2, Order::Forward).unwrap();

    playlist.set_order(Order::Reverse);

    assert_eq!(playlist.current(), &2);
    assert_eq!(playlist.previous_index(), Some(3));
    assert_eq!(playlist.next_index(), Some(1));
    assert_eq!(playlist.on_finished(EndBehavior::Related), Some(&1));
    assert_eq!(playlist.on_finished(EndBehavior::Related), Some(&0));
    assert_eq!(playlist.on_finished(EndBehavior::Related), None);
    assert_eq!(playlist.current(), &0);
}
