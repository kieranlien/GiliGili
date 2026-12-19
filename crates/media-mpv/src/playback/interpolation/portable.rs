use std::sync::{Arc, atomic::Ordering};

use image::RgbaImage;
use libmpv2::Mpv;
use media_core::playback::{Frame, BgraImage, interpolation::classify};

use super::{
    *,
    component::{Process, REVISION},
};
use crate::playback::renderer::Renderer;

#[derive(Default)]
struct Rife(Option<Process>);

impl Generator for Rife {
    type Image = Arc<RgbaImage>;

    fn generate(&mut self, pair: Pair<Self::Image>) -> Output<Self::Image> {
        if self.0.as_ref().is_none_or(|worker| worker.quality != pair.quality) {
            self.0 = Some(Process::start(pair.quality)?);
        }
        let a = &pair.previous;
        let b = &pair.current;
        let (w, h) = a.dimensions();
        if (w, h) != b.dimensions() || w.min(h) == 0 {
            return Err(State::Discontinuity);
        }
        let mut total = 0;
        let mut changed = 0;
        for row in 0..36 {
            for col in 0..64 {
                let x = (2 * col + 1) * w / 128;
                let y = (2 * row + 1) * h / 72;
                let luma = |image: &RgbaImage| {
                    let [b, g, r, _] = image.get_pixel(x, y).0.map(u32::from);
                    (29 * b + 150 * g + 77 * r) >> 8
                };
                let diff = luma(a).abs_diff(luma(b));
                total += diff;
                changed += u32::from(diff > 12);
            }
        }
        let state = classify(total as f32 / 2304., changed as f32 / 2304.);
        if state != State::Active {
            return Ok((pair.previous, state));
        }
        let output = self.0.as_mut().ok_or(State::Failed)?.run(a, b).map_err(|error| {
            eprintln!("RIFE 推理失败（{error}）");
            State::Failed
        })?;
        Ok((Arc::new(output), State::Active))
    }
}

struct Delivery {
    mid: Option<(Instant, Frame)>,
    target: Instant,
    original: Frame,
}

pub(in crate::playback) struct Session<'a> {
    mpv: &'a Mpv,
    pipeline: Pipeline<Rife>,
    previous: Option<(f64, Arc<RgbaImage>)>,
    delivery: Option<Delivery>,
    revision: usize,
    pub(in crate::playback) prefs: Interpolation,
}

impl<'a> Session<'a> {
    pub(in crate::playback) fn new(mpv: &'a Mpv, prefs: Interpolation) -> Self {
        Self {
            mpv,
            pipeline: Pipeline::default(),
            previous: None,
            delivery: None,
            revision: REVISION.load(Ordering::Acquire),
            prefs,
        }
    }

    pub(in crate::playback) fn reset(&mut self) {
        *self = Self::new(self.mpv, self.prefs);
    }

    pub(in crate::playback) fn discard(&mut self) {
        self.previous = None;
        self.delivery = None;
    }

    pub(in crate::playback) fn update(
        &mut self,
        video: Option<&VideoStreamInfo>,
        speed: f64,
        playing: bool,
        stats: &PlaybackStats,
    ) -> Report {
        if self.revision != REVISION.load(Ordering::Acquire) {
            self.reset();
        }
        let report = self.pipeline.update(
            self.prefs,
            video,
            speed,
            playing,
            stats,
            self.prefs.engine.resolve() == Engine::Rife,
        );
        if !playing || self.pipeline.fps.is_none() {
            self.discard();
        }
        report
    }

    pub(in crate::playback) fn deadline(&self) -> Option<Instant> {
        self.delivery
            .as_ref()
            .map(|d| d.mid.as_ref().map_or(d.target, |(at, _)| *at))
    }

    pub(in crate::playback) fn due(&mut self) -> Option<Frame> {
        let delivery = self.delivery.as_mut()?;
        let now = Instant::now();
        if now >= delivery.target {
            return Some(self.delivery.take()?.original);
        }
        if delivery.mid.as_ref().is_some_and(|(at, _)| *at <= now) {
            let (_, mid) = delivery.mid.take()?;
            if delivery.target.duration_since(now) > Duration::from_millis(4) {
                return Some(mid);
            }
        }
        None
    }

    pub(in crate::playback) fn timing(&mut self, renderer: &mut Renderer<'_>) -> Option<(Instant, f64)> {
        self.pipeline.fps?;
        let now = Instant::now();
        if let Err(reason) = self.pipeline.load.quality(now, self.prefs.quality) {
            self.pipeline.report.state = reason;
            self.previous = None;
            return None;
        }
        let target = renderer.next_target()?;
        let pts = self.mpv.get_property::<f64>("time-pos").ok()?;
        Some((target, pts))
    }

    pub(in crate::playback) fn schedule(
        &mut self,
        renderer: &Renderer<'_>,
        timing: Option<(Instant, f64)>,
        frame: Frame,
    ) -> Option<Frame> {
        let Some((target, pts)) = timing else {
            return Some(frame);
        };
        let (frame, pixels) = match frame {
            Frame::Shared(surface) => {
                let size = surface.size();
                if size[0].max(size[1]) > 1920 || size[0].min(size[1]) > 1080 {
                    self.pipeline.report.state = State::Resolution;
                    self.previous = None;
                    return Some(Frame::Shared(surface));
                }
                let Ok(pixels) = renderer.capture(&surface) else {
                    self.previous = None;
                    self.pipeline.report.state = State::Unsupported;
                    return Some(Frame::Shared(surface));
                };
                (Frame::Shared(surface), pixels.into_bgra())
            }
            Frame::Pixels(image) => {
                let pixels = image.into_bgra();
                if pixels.width().max(pixels.height()) > 1920
                    || pixels.width().min(pixels.height()) > 1080
                {
                    self.pipeline.report.state = State::Resolution;
                    self.previous = None;
                    return Some(Frame::Pixels(BgraImage::from_bgra(pixels)));
                }
                (Frame::Pixels(BgraImage::from_bgra(pixels.clone())), pixels)
            }
        };
        let current = Arc::new(pixels);
        let mid = (|| {
            let (start, previous) = self.previous.replace((pts, current.clone()))?;
            if previous.dimensions() != current.dimensions() {
                return None;
            }
            let Some(timing) = Timing::between(start, pts, self.pipeline.fps?) else {
                self.pipeline.report.state = State::Discontinuity;
                return None;
            };
            let at = target.checked_sub(Duration::from_secs_f64(pts - timing.midpoint))?;
            let budget = (at + Duration::from_millis(3)).saturating_duration_since(Instant::now());
            let pixels = self.pipeline.generate(previous, current, [start, pts], budget)?;
            Some((at, Frame::Pixels(BgraImage::from_bgra(Arc::unwrap_or_clone(pixels)))))
        })();
        self.delivery = Some(Delivery { mid, target, original: frame });
        self.due()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::{initialize_mpv, diagnostics::video_info};
    use media_core::playback::HardwareDecode;

    #[test]
    #[ignore = "requires signed RIFE package, Vulkan and a 24 fps SDR motion clip"]
    fn render_clock_schedules_one_midpoint_between_originals() {
        let (mpv, configured) = initialize_mpv(|init| {
            init.set_property("config", "no")?;
            init.set_property("vo", "libmpv")?;
            init.set_option("ao", "null")?;
            init.set_option("video-sync", "audio")
        })
        .unwrap();
        configured.unwrap();
        let mut renderer = Renderer::software(&mpv, HardwareDecode::Off, Default::default()).unwrap();
        let mut session = Session::new(
            &mpv,
            Interpolation {
                enabled: true,
                engine: Engine::Rife,
                quality: Quality::Performance,
            },
        );
        mpv.command("loadfile", &[&std::env::var("GILIGILI_INTERPOLATION_CLIP").unwrap()])
            .unwrap();
        let start = Instant::now();
        let width = std::env::var("GILIGILI_RIFE_TEST_WIDTH")
            .ok()
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(640);
        let mut inputs = 0;
        let mut outputs = 0;
        let mut pairs = 0;
        let mut info = None;
        while start.elapsed() < Duration::from_secs(8) {
            if let Some(at) = session.deadline() {
                thread::sleep(at.saturating_duration_since(Instant::now()));
                outputs += usize::from(session.due().is_some());
                continue;
            }
            let timing = session.timing(&mut renderer);
            if let Some(frame) = renderer
                .frame(Some([1280, 720]), 0, [width, width * 9 / 16], false)
                .unwrap()
            {
                inputs += 1;
                if info.is_none() {
                    let video = video_info(&mpv);
                    if eligible(&video, 1.).is_ok() {
                        session.update(Some(&video), 1., true, &PlaybackStats::default());
                        info = Some(video);
                    }
                }
                pairs += usize::from(timing.is_some());
                outputs += usize::from(session.schedule(&renderer, timing, frame).is_some());
            } else {
                thread::sleep(Duration::from_millis(1));
            }
        }
        eprintln!(
            "{inputs} originals, {pairs} timed, {outputs} delivered, {:?}",
            session.pipeline.report
        );
        assert!(outputs > inputs + 30);
        session.reset();
        assert!(session.due().is_none());
        assert!(session.previous.is_none());
    }
}
