use std::cell::Cell;

use gpui::{AppContext, HeadlessAppContext, Render};
use gpui_platform_macos::{AppleTextSystem, metal_renderer::MetalHeadlessRenderer};

use super::super::*;
use super::Bitmap;

fn lines(mode: Mode, viewport: Size<Pixels>, scale: f32) -> Layout {
    let cues = if mode == Mode::Advanced {
        vec![tests::fading_vip()]
    } else {
        [
            ("普通白字 Abc 00:12", 0xffffff, false),
            ("黑色文字 ABC", 0, false),
            ("深蓝字 123", 0x142279, false),
            ("渐变VIP ABC", 0xffffff, true),
            ("Hello 😀 混排", 0xee3344, false),
            ("绿色文字", 0x33ff77, false),
        ]
        .into_iter()
        .map(|(label, color, colorful)| Cue {
            occurrences: Default::default(),
            position: 0.,
            mode,
            font_size: None,
            color,
            colorful,
            parts: smallvec::smallvec![Part::Text(label.into())],
            advanced: None,
            own: false,
        })
        .collect()
    };
    let style = Style {
        line_height: 1.72,
        outline: 1.5,
        font_size: 21.,
        font_weight: 600,
        ..tests::layout().style
    };
    let font = Font {
        family: "PingFang SC".into(),
        weight: FontWeight(600.),
        ..Default::default()
    };
    Layout::new(Arc::new(cues), style, viewport, font, 150., scale)
}

fn samples(mode: Mode) -> [f64; 8] {
    let end = if mode == Mode::Scroll { 6. } else { 4. };
    [0.01, 0.79, 0.80, 0.82, 1.63, 2.44, end - 0.7, end - 0.02]
}

#[test]
fn visible_lines_keep_the_same_pixels_and_baseline_until_exit() {
    let mut app = tests::apple_app();
    app.add_empty_window().update(|window, cx| {
        for scale in [1., 2.] {
            for mode in [Mode::Scroll, Mode::Top, Mode::Bottom] {
                let mut layout = lines(mode, size(px(360.), px(235.)), scale);
                let mut first = None;
                for position in samples(mode) {
                    layout.update(position, None, window, cx);
                    assert_eq!(layout.active.len(), 6);
                    assert_eq!(layout.active[0].text.jump.as_ref().unwrap().seconds, 12);
                    for item in &layout.active {
                        let x = item.motion.x(position);
                        let expected = if mode == Mode::Scroll {
                            360. - position * (360. + item.motion.width) / 6.
                        } else {
                            (360. - item.motion.width) / 2.
                        };
                        assert!((x - expected).abs() < 0.001);
                    }
                    let frames = layout
                        .active
                        .iter()
                        .enumerate()
                        .map(|(i, item)| match &item.text.bitmap {
                            Bitmap::Visible(line) if i < 4 => Some((
                                line.image.id,
                                line.bounds,
                                item.motion.y,
                                line.image.as_bytes(0).unwrap().to_vec(),
                            )),
                            Bitmap::Native if i >= 4 => None,
                            _ => panic!("unexpected path at {position} for line {i} at {scale}x"),
                        })
                        .collect::<Vec<_>>();
                    assert!(first.get_or_insert_with(|| frames.clone()) == &frames);
                }
                layout.update(7., None, window, cx);
                assert!(layout.active.is_empty());
            }
        }
    });
}

struct Scene {
    mode: Mode,
    layout: Rc<RefCell<Option<Layout>>>,
    time: Rc<Cell<f64>>,
}

impl Render for Scene {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let state = self.layout.clone();
        let time = self.time.clone();
        let mode = self.mode;
        div().size_full().bg(rgb(0x777777)).child(
            div().size_full().opacity(0.72).child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        let mut data = state.borrow_mut();
                        let layout =
                            data.get_or_insert_with(|| lines(mode, bounds.size, window.scale_factor()));
                        layout.update(time.get(), None, window, cx);
                        for mut cue in layout.draw_cues(bounds, true) {
                            if mode == Mode::Scroll {
                                cue.placement.origin.x = px(36.);
                            }
                            cue.paint(bounds, None, None, window, cx);
                        }
                    },
                )
                .size_full(),
            ),
        )
    }
}

fn metal_frames(
    modes: &[Mode],
    times: impl Fn(Mode) -> Vec<f64>,
    mut check: impl FnMut(Mode, f32, Vec<image::RgbaImage>),
) {
    let mut cx =
        HeadlessAppContext::with_platform(Arc::new(AppleTextSystem::new()), Arc::new(()), || {
            Ok(Some(Box::new(MetalHeadlessRenderer::new()?)))
        });
    for &mode in modes {
        let layout = Rc::new(RefCell::new(None));
        let time = Rc::new(Cell::new(0.01));
        let win = cx
            .open_window(size(px(360.), px(235.)), |_, app| {
                app.new(|_| Scene { mode, layout: layout.clone(), time: time.clone() })
            })
            .unwrap();
        for scale in [1., 2.] {
            cx.simulate_window_scale_factor_change(win.into(), scale);
            *layout.borrow_mut() = None;
            let mut frames = Vec::new();
            for at in times(mode) {
                time.set(at);
                cx.update_window(win.into(), |_, w, cx| {
                    w.refresh();
                    let _ = w.draw(cx);
                })
                .unwrap();
                cx.run_until_parked();
                let img = cx.capture_screenshot(win.into()).unwrap();
                assert_eq!(img.dimensions(), (360 * scale as u32, 235 * scale as u32));
                frames.push(img);
            }
            check(mode, scale, frames);
        }
    }
}

#[test]
#[ignore = "requires Metal rendering"]
fn metal_danmaku_pixels_are_stable_across_batches_and_exit() {
    metal_frames(
        &[Mode::Top, Mode::Bottom, Mode::Scroll],
        |mode| samples(mode).into_iter().chain([7.]).collect(),
        |mode, scale, mut frames| {
            let blank = frames.pop().unwrap();
            let background = blank.get_pixel(0, 0);
            assert!(blank.pixels().all(|pixel| pixel == background));
            let first = &frames[0];
            let rows = first
                .rows()
                .map(|mut row| row.any(|p| p != background))
                .collect::<Vec<_>>();
            assert!(rows.split(|occupied| !*occupied).filter(|row| row.len() > 5).count() >= 6);
            for (img, at) in frames.iter().zip(samples(mode)) {
                let diff = img.pixels().zip(first.pixels()).filter(|(a, b)| a != b).count();
                assert_eq!(diff, 0, "{mode:?}, {scale}x at {at}s");
            }
        },
    );
}

#[test]
#[ignore = "requires Metal rendering"]
fn metal_mirrored_vip_keeps_both_gradient_ends_while_fading() {
    metal_frames(
        &[Mode::Advanced],
        |_| vec![0., 3., 6.1],
        |_, _, frames| {
            let contrast = |image: &image::RgbaImage| {
                let mut pink = 0;
                let mut blue = 0;
                for pixel in image.pixels() {
                    let diff = i32::from(pixel[0]) - i32::from(pixel[2]);
                    pink = pink.max(diff);
                    blue = blue.max(-diff);
                }
                (pink, blue)
            };
            let full = contrast(&frames[0]);
            let half = contrast(&frames[1]);
            assert!(half.0 > 5 && half.1 > 5, "{half:?}");
            assert!(full.0 > half.0 && full.1 > half.1, "{full:?} {half:?}");
            assert_eq!(contrast(&frames[2]), (0, 0));
        },
    );
}

fn crowded(count: usize, interval: f64, label: &str) -> Arc<Vec<Cue>> {
    Arc::new(
        (0..count)
            .map(|i| Cue {
                occurrences: Default::default(),
                position: i as f64 * interval,
                mode: Mode::Scroll,
                font_size: None,
                color: 0xffffff,
                colorful: false,
                parts: smallvec::smallvec![Part::Text(label.into())],
                advanced: None,
                own: false,
            })
            .collect(),
    )
}

fn cached(layout: &Layout) -> impl Iterator<Item = &super::Line> {
    let face = layout.raster.get().unwrap().as_ref().unwrap();
    layout
        .active
        .iter()
        .chain(face.upcoming.iter().map(|(_, item)| item))
        .filter_map(|item| {
            if let Bitmap::Visible(line) = &item.text.bitmap {
                Some(line)
            } else {
                None
            }
        })
}

#[test]
fn active_and_prepared_bitmaps_share_entry_and_byte_limits() {
    let mut app = tests::apple_app();
    app.add_empty_window().update(|window, cx| {
        for (scale, label) in [(1., "MW"), (2., "MWMWMWMWMWMW")] {
            let mut layout = lines(Mode::Scroll, size(px(500.), px(100.)), scale);
            layout.cues = crowded(180, 0.02, label);
            layout.style.massive = true;
            let mut peak = (0, 0);
            for tick in 0..=240 {
                layout.update(f64::from(tick) / 60., None, window, cx);
                let count = cached(&layout).count();
                let bytes = cached(&layout).map(|line| line.bytes).sum::<usize>();
                assert!(count <= 128 && bytes <= 6 * 1024 * 1024);
                peak = (peak.0.max(count), peak.1.max(bytes));
            }
            if scale == 1. {
                assert_eq!(peak.0, 128)
            } else {
                assert!(peak.1 > 5 * 1024 * 1024)
            }
            assert!(
                layout
                    .active
                    .iter()
                    .any(|item| matches!(item.text.bitmap, Bitmap::Native))
            );
            layout.update(30., None, window, cx);
            assert_eq!(cached(&layout).count(), 0);
        }
    });
}

#[test]
fn crowded_lanes_bound_outer_redraws_and_release_bitmaps_on_seek_and_clear() {
    use gpui::ViewElement;
    struct Player {
        overlay: Entity<Overlay>,
        cues: Arc<Vec<Cue>>,
        revision: u64,
        renders: usize,
    }
    impl Render for Player {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            div()
                .size_full()
                .font_family("PingFang SC")
                .child(ViewElement::new(VideoOverlay {
                    overlay: self.overlay.clone(),
                    cues: self.cues.clone(),
                    style: Style {
                        font_size: 21.,
                        outline: 1.5,
                        ..tests::layout().style
                    },
                    timeline: Timeline::Video {
                        duration: 120.,
                        picture: size(px(784.), px(175.)),
                        seek_revision: self.revision,
                        mask: None,
                        interaction: None,
                    },
                }))
        }
    }
    let mut app = tests::apple_app();
    let (player, cx) = app.add_window_view(|_, cx| Player {
        overlay: cx.new(|_| Overlay::default()),
        cues: crowded(180, 0.1, "MWMWMWMWMWMWMWMW"),
        revision: 0,
        renders: 0,
    });
    cx.simulate_resize(size(px(784.), px(175.)));
    let (overlay, state) = cx.update(|_, cx| {
        let overlay = player.read(cx).overlay.clone();
        (overlay.clone(), overlay.read(cx).state.clone())
    });
    let start = Instant::now() + Duration::from_secs(3600);
    state.borrow_mut().clock.observe(0., true, 1., start);
    cx.update(|_, cx| player.update(cx, |_, cx| cx.notify()));
    cx.run_until_parked();
    let initial = cx.update(|_, cx| player.read(cx).renders);
    let mut prepared = false;
    for tick in 1..=720 {
        cx.update(|window, cx| {
            let mut clock = Clock::default();
            clock.observe(f64::from(tick) / 60., true, 1., start);
            overlay.update(cx, |overlay, cx| overlay.set_video_clock(clock, window, cx));
            window.simulate_next_frame(cx);
        });
        cx.run_until_parked();
        let state = state.borrow();
        let layout = state.layout.as_ref().unwrap();
        prepared |= !layout.raster.get().unwrap().as_ref().unwrap().upcoming.is_empty();
    }
    let renders = cx.update(|_, cx| player.read(cx).renders) - initial;
    assert!(prepared && renders <= 30, "{renders} outer redraws");
    let images = || {
        let state = state.borrow();
        let layout = state.layout.as_ref().unwrap();
        let images = cached(layout)
            .map(|line| Arc::downgrade(&line.image))
            .collect::<Vec<_>>();
        assert!(!images.is_empty());
        images
    };
    let before = images();
    assert_eq!(state.borrow().layout.as_ref().unwrap().position, 12.);
    cx.update(|_, cx| {
        player.update(cx, |player, cx| {
            player.revision += 1;
            state.borrow_mut().clock.observe(1., false, 1., start);
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert!(before.iter().all(|image| image.upgrade().is_none()));
    let after = images();
    cx.update(|_, cx| overlay.read(cx).clear());
    assert!(state.borrow().layout.is_none());
    assert!(state.borrow().next_paint.is_none());
    assert!(after.iter().all(|image| image.upgrade().is_none()));
}
