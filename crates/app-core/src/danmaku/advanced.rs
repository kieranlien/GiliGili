#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Coordinate {
    Absolute(f32),
    Relative(f32),
}

impl Coordinate {
    fn resolve(self, extent: f32, text: f32) -> f32 {
        match self {
            Self::Absolute(value) => value,
            Self::Relative(fraction) => {
                let position = fraction * extent;
                if fraction > 0.8 && fraction < 1. && position + text > extent {
                    position - text
                } else {
                    position
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Trajectory {
    Line { from: [Coordinate; 2], to: [Coordinate; 2] },
    Path(Polyline),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Polyline {
    start: [f32; 2],
    segments: Vec<Waypoint>,
}

#[derive(Clone, Debug, PartialEq)]
struct Waypoint {
    position: [f32; 2],
    distance: f64,
}

impl Polyline {
    pub fn new(points: impl IntoIterator<Item = [f32; 2]>) -> Option<Self> {
        let mut points = points.into_iter();
        let start = points.next()?;
        if !start.iter().all(|n| n.is_finite()) {
            return None;
        }
        let mut previous = start;
        let mut distance = 0.;
        let mut segments = Vec::new();
        for position in points {
            if previous == position {
                continue;
            }
            let delta = |axis: usize| f64::from(position[axis]) - f64::from(previous[axis]);
            distance += delta(0).hypot(delta(1));
            if !distance.is_finite() {
                return None;
            }
            segments.push(Waypoint { position, distance });
            previous = position;
        }
        Some(Self { start, segments })
    }

    fn sample(&self, fraction: f64) -> [f32; 2] {
        let Some(last) = self.segments.last() else {
            return self.start;
        };
        if fraction >= 1. {
            return last.position;
        }
        let distance = fraction * last.distance;
        let index = self.segments.partition_point(|point| point.distance < distance);
        let end = &self.segments[index];
        let (start, offset) = self.segments[..index]
            .last()
            .map_or((self.start, 0.), |point| (point.position, point.distance));
        let progress = (distance - offset) / (end.distance - offset);
        std::array::from_fn(|axis| interpolate(start[axis], end.position[axis], progress))
    }
}

fn interpolate(from: f32, to: f32, progress: f64) -> f32 {
    (f64::from(from) * (1. - progress) + f64::from(to) * progress) as f32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Layer {
    pub segment: u64,
    pub order: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Advanced {
    pub layer: Layer,
    pub text: String,
    pub family: Option<String>,
    pub trajectory: Trajectory,
    pub alpha: (f32, f32),
    pub duration: f64,
    pub travel: f64,
    pub delay: f64,
    pub ease_in: bool,
    pub outline: bool,
    pub rotation: f32,
    pub horizontal_scale: f32,
}

impl Advanced {
    pub fn movement_start(&self) -> Option<f64> {
        let moving = match &self.trajectory {
            Trajectory::Line { from, to } => from != to,
            Trajectory::Path(path) => !path.segments.is_empty(),
        };
        (moving && self.delay < self.duration).then_some(self.delay)
    }

    pub fn animating(&self, elapsed: f64) -> bool {
        elapsed < self.duration
            && (self.alpha.0 != self.alpha.1
                || self
                    .movement_start()
                    .is_some_and(|start| elapsed >= start && elapsed < start + self.travel))
    }

    pub fn sample(&self, elapsed: f64, viewport: [f32; 2], text: [f32; 2]) -> ([f32; 2], f32) {
        let t = if elapsed < self.delay {
            0.
        } else if self.travel == 0. {
            1.
        } else {
            ((elapsed - self.delay) / self.travel).clamp(0., 1.)
        };
        let progress = if self.ease_in { t * t } else { t * (2. - t) };
        let offset = match &self.trajectory {
            Trajectory::Line { from, to } => std::array::from_fn(|axis| {
                let resolve = |point: &[Coordinate; 2]| {
                    let anchor = matches!(point, [Coordinate::Relative(_), Coordinate::Relative(_)]);
                    point[axis].resolve(viewport[axis], if anchor { text[axis] } else { 0. })
                };
                interpolate(resolve(from), resolve(to), progress)
            }),
            Trajectory::Path(path) => path.sample(progress),
        };
        let fade = (elapsed / self.duration).clamp(0., 1.);
        (offset, interpolate(self.alpha.0, self.alpha.1, fade))
    }
}
