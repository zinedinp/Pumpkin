//! Density functions read from JSON at runtime and sampled one point at a time, like vanilla
//! `RandomState.getSampler(function).sampleValue(SamplerContext.EMPTY_UNCACHED, x, y, z)`.
//!
//! The terrain router is compiled from the vanilla files at build time. This covers density
//! functions a datapack names elsewhere, such as a structure pool element's
//! `corner_constraint`. Without a sampling context, caches pass their input through and the
//! blending and beardifier hooks read their defaults.

use std::sync::{Arc, LazyLock};

use dashmap::DashMap;
use pumpkin_data::{
    chunk::DoublePerlinNoiseParameters, density_function::vanilla_density_function,
    noise_router::InterpolatedNoiseSamplerData,
};
use pumpkin_util::math::{cos, floor_div, floor_mod, lerp, vector3::Vector3};
use serde_json::{Map, Value};

use crate::generation::{
    GlobalRandomConfig,
    noise::{
        perlin::DoublePerlinNoiseSampler,
        router::{
            density_function::{
                StaticIndependentChunkNoiseFunctionComponentImpl, misc::EndIsland,
                noise::InterpolatedNoiseSampler,
            },
            proto_noise_router::DoublePerlinNoiseBuilder,
        },
    },
};

/// `DensityFunctions.MAX_REASONABLE_NOISE_VALUE`.
const MAX_REASONABLE_NOISE_VALUE: f32 = 1_000_000.0;
/// `ShiftNoiseFunction.COORDINATE_FACTOR`.
const SHIFT_COORDINATE_FACTOR: f64 = 0.25;
/// `ShiftNoiseFunction.VALUE_FACTOR`.
const SHIFT_VALUE_FACTOR: f32 = 4.0;
/// `DimensionType.MIN_Y * 2` and `DimensionType.MAX_Y * 2`, the bounds of a top surface search.
const TOP_SURFACE_BOUNDS: (i64, i64) = (-4064, 4062);
/// `BlendedNoise.SCALE_RANGE`.
const BLENDED_SCALE_RANGE: (f64, f64) = (0.001, 1000.0);
/// `DimensionType.MIN_Y` and `DimensionType.MAX_Y`, the range of a vertical anchor's offset.
const ANCHOR_OFFSET_RANGE: (i64, i64) = (-2032, 2031);

static DATAPACK_FUNCTIONS: LazyLock<DashMap<String, Value>> = LazyLock::new(DashMap::new);

/// Registers a `worldgen/density_function` entry from a datapack. It shadows a vanilla entry
/// with the same id.
pub fn register_datapack_density_function(id: &str, json: Value) {
    DATAPACK_FUNCTIONS.insert(qualified(id), json);
}

/// Forgets the datapack density functions, e.g. before the datapacks reload.
pub fn clear_datapack_density_functions() {
    DATAPACK_FUNCTIONS.clear();
}

fn qualified(id: &str) -> String {
    if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    }
}

fn registered(id: &str) -> Result<Value, String> {
    if let Some(json) = DATAPACK_FUNCTIONS.get(id) {
        return Ok(json.clone());
    }
    let vanilla = id
        .strip_prefix("minecraft:")
        .and_then(vanilla_density_function)
        .ok_or_else(|| format!("Unknown density function {id}"))?;
    serde_json::from_str(vanilla).map_err(|e| format!("Invalid vanilla density function {id}: {e}"))
}

/// The bounds vertical anchors resolve against, vanilla's `VerticalAnchor.Context`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct VerticalAnchors {
    pub min_y: i32,
    pub height: i32,
    pub sea_level: i32,
}

/// `VerticalAnchor`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum VerticalAnchor {
    Absolute(i32),
    AboveBottom(i32),
    BelowTop(i32),
    RelativeToSeaLevel(i32),
}

impl VerticalAnchor {
    const fn resolve(self, anchors: VerticalAnchors) -> i32 {
        match self {
            Self::Absolute(y) => y,
            Self::AboveBottom(offset) => anchors.min_y + offset,
            Self::BelowTop(offset) => anchors.min_y + anchors.height - 1 - offset,
            Self::RelativeToSeaLevel(offset) => anchors.sea_level + offset,
        }
    }
}

/// A parsed density function, not yet bound to a world seed. The parts that hold per-world
/// state sit beside the tree, so each world builds its own.
pub struct DensityFunction {
    root: Node,
    noises: Vec<NoiseSpec>,
    fields: Vec<FieldSpec>,
}

/// A density function bound to a world's noises and height bounds.
pub struct DensitySampler {
    function: Arc<DensityFunction>,
    noises: Box<[DoublePerlinNoiseSampler]>,
    fields: Box<[Field]>,
    seed: u64,
    legacy_random_source: bool,
    anchors: VerticalAnchors,
}

enum NoiseSpec {
    /// A `noise` function's noise.
    Density(&'static DoublePerlinNoiseParameters),
    /// A shift function's offset noise.
    Offset(&'static DoublePerlinNoiseParameters),
}

/// A generator sampled at the block that keeps its own seeded state.
enum FieldSpec {
    EndIslands,
    BlendedNoise(InterpolatedNoiseSamplerData),
}

enum Field {
    EndIslands(EndIsland),
    BlendedNoise(InterpolatedNoiseSampler),
}

#[derive(Clone, Copy)]
enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    const fn choose(self, x: i32, y: i32, z: i32) -> i32 {
        match self {
            Self::X => x,
            Self::Y => y,
            Self::Z => z,
        }
    }
}

#[derive(Clone, Copy)]
enum Tiling {
    ClampToEdge,
    Repeat,
    MirroredRepeat,
}

#[derive(Clone, Copy)]
enum DistanceMetric {
    Euclidean,
    EuclideanSquared,
    Manhattan,
    Chebyshev,
}

impl DistanceMetric {
    fn compute(self, dx: f32, dy: f32, dz: f32) -> f32 {
        match self {
            Self::Euclidean => (dx * dx + dy * dy + dz * dz).sqrt(),
            Self::EuclideanSquared => dx * dx + dy * dy + dz * dz,
            Self::Manhattan => dx.abs() + dy.abs() + dz.abs(),
            Self::Chebyshev => java_max(java_max(dx.abs(), dy.abs()), dz.abs()),
        }
    }
}

/// `GradientFunction.Coordinate`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Coordinate {
    Absolute(i32),
    Anchor(VerticalAnchor),
}

/// `GradientFunction`.
struct Gradient {
    axis: Axis,
    tiling: Tiling,
    from: Coordinate,
    to: Coordinate,
    from_value: f32,
    to_value: f32,
}

impl Gradient {
    fn sample(&self, anchors: VerticalAnchors, x: i32, y: i32, z: i32) -> f32 {
        let resolve = |coordinate| match coordinate {
            Coordinate::Absolute(value) => value,
            Coordinate::Anchor(anchor) => anchor.resolve(anchors),
        };
        let from = resolve(self.from);
        let mut to = resolve(self.to);
        if from == to {
            to = from + 1;
        }
        let range = to - from;
        let factor = (self.to_value - self.from_value) / range as f32;
        let coordinate = self.axis.choose(x, y, z);
        match self.tiling {
            Tiling::ClampToEdge => {
                let relative = coordinate.clamp(from.min(to), from.max(to)) - from;
                self.from_value + relative as f32 * factor
            }
            Tiling::Repeat => self.from_value + floor_mod(coordinate - from, range) as f32 * factor,
            Tiling::MirroredRepeat => {
                let relative = coordinate - from;
                let tile = floor_div(relative, range);
                let local = relative - tile * range;
                if tile & 1 == 0 {
                    self.from_value + local as f32 * factor
                } else {
                    self.from_value + (range - local) as f32 * factor
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum ShiftKind {
    /// `shift_a`: x and z, y is zero.
    A,
    /// `shift_b`: z and x swapped, y is zero.
    B,
    /// `shift`: all three axes.
    Xyz,
}

#[derive(Clone, Copy)]
enum UnaryOp {
    Abs,
    Square,
    Cube,
    Sqrt,
    HalfNegative,
    QuarterNegative,
    Reciprocal,
    Negate,
    Squeeze,
    Log,
    Sign,
}

#[derive(Clone, Copy)]
enum RoundOp {
    Floor,
    Round,
    Ceil,
    Truncate,
}

#[derive(Clone, Copy)]
enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
}

#[derive(Clone, Copy)]
enum UpscaleMode {
    NearestNeighbor,
    InterpolateLinear,
    InterpolateCosine,
    InterpolateCubic,
    BSplineCubic,
}

impl UpscaleMode {
    const fn samples_before(self) -> i32 {
        match self {
            Self::NearestNeighbor | Self::InterpolateLinear | Self::InterpolateCosine => 0,
            Self::InterpolateCubic | Self::BSplineCubic => 1,
        }
    }

    const fn sample_count(self) -> i32 {
        match self {
            Self::NearestNeighbor => 1,
            Self::InterpolateLinear | Self::InterpolateCosine => 2,
            Self::InterpolateCubic | Self::BSplineCubic => 4,
        }
    }

    const fn exact_value_on_vertex(self) -> bool {
        !matches!(self, Self::BSplineCubic)
    }

    /// `Upscaler.Coefficients.compute`: the weights of the samples around a point `alpha` of
    /// the way through its cell.
    fn coefficients(self, alpha: f32) -> Vec<f32> {
        let linear = |alpha: f32| vec![1.0 - alpha, alpha];
        let square = alpha * alpha;
        let cube = square * alpha;
        match self {
            Self::NearestNeighbor => vec![1.0],
            Self::InterpolateLinear => linear(alpha),
            Self::InterpolateCosine => linear(-(cos(std::f32::consts::PI * alpha) - 1.0) / 2.0),
            Self::InterpolateCubic => vec![
                -0.5 * cube + square - 0.5 * alpha,
                1.5 * cube - 2.5 * square + 1.0,
                -1.5 * cube + 2.0 * square + 0.5 * alpha,
                0.5 * cube - 0.5 * square,
            ],
            Self::BSplineCubic => {
                let inverse = 1.0 - alpha;
                vec![
                    inverse * inverse * inverse / 6.0,
                    (3.0 * cube - 6.0 * square + 4.0) / 6.0,
                    (-3.0 * cube + 3.0 * square + 3.0 * alpha + 1.0) / 6.0,
                    cube / 6.0,
                ]
            }
        }
    }
}

#[derive(Clone, Copy)]
struct UpscaleAxis {
    mode: UpscaleMode,
    cell_size: i32,
}

enum Spline {
    Constant(f32),
    Multipoint {
        coordinate: Box<Node>,
        locations: Vec<f32>,
        values: Vec<Self>,
        derivatives: Vec<f32>,
    },
}

enum Node {
    Constant(f32),
    /// A value the sampling context would supply: `blend_alpha`, `blend_offset` and
    /// `beardifier` read their defaults. Not a constant to the compile-time shortcuts.
    ContextDefault(f32),
    Noise {
        noise: usize,
        xz_scale: f64,
        y_scale: f64,
        shift: Box<[Self; 3]>,
    },
    Shift {
        noise: usize,
        kind: ShiftKind,
    },
    Field(usize),
    DistanceToPoint {
        point: [i32; 3],
        metric: DistanceMetric,
    },
    Gradient(Gradient),
    Unary(UnaryOp, Box<Self>),
    Round {
        op: RoundOp,
        input: Box<Self>,
        multiple: Box<Self>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Self>,
        right: Box<Self>,
    },
    Pow {
        base: Box<Self>,
        exponent: Box<Self>,
    },
    Spline(Spline),
    Lerp {
        alpha: Box<Self>,
        first: Box<Self>,
        second: Box<Self>,
    },
    Clamp {
        input: Box<Self>,
        min: f32,
        max: f32,
    },
    RangeChoice {
        input: Box<Self>,
        min_inclusive: f32,
        max_exclusive: f32,
        when_in_range: Box<Self>,
        when_out_of_range: Box<Self>,
    },
    IntervalSelect {
        input: Box<Self>,
        thresholds: Vec<f32>,
        functions: Vec<Self>,
    },
    Upscale {
        input: Box<Self>,
        axes: [UpscaleAxis; 3],
    },
    Slice {
        axis: Axis,
        coordinate: i32,
        input: Box<Self>,
    },
    FindTopSurface {
        density: Box<Self>,
        upper_bound: Box<Self>,
        lower_bound: i32,
        cell_height: i32,
    },
    DomainWarp {
        input: Box<Self>,
        offsets: Box<[Self; 3]>,
    },
}

impl Node {
    const fn constant(&self) -> Option<f32> {
        match self {
            Self::Constant(value) => Some(*value),
            _ => None,
        }
    }

    /// `DensityFunctions.zero()`, compared like the record: `-0.0` is not zero.
    fn is_zero(&self) -> bool {
        self.constant().is_some_and(|value| value.to_bits() == 0)
    }
}

impl DensityFunction {
    /// Reads a density function the way vanilla's `DensityFunction.CODEC` does: a number, the
    /// id of a registered function, or an inline object. References are inlined.
    pub fn parse(json: &Value) -> Result<Self, String> {
        let mut parser = Parser::default();
        let root = parser.function(json)?;
        Ok(Self {
            root,
            noises: parser.noises,
            fields: parser.fields,
        })
    }

    /// Binds the function to a world, like vanilla `RandomState.getSampler`.
    #[must_use]
    pub fn sampler(
        self: &Arc<Self>,
        random_config: &GlobalRandomConfig,
        anchors: VerticalAnchors,
    ) -> DensitySampler {
        let noises = self
            .noises
            .iter()
            .map(|noise| match noise {
                NoiseSpec::Density(parameters) => {
                    DoublePerlinNoiseBuilder::get_density_noise_sampler(random_config, parameters)
                }
                NoiseSpec::Offset(parameters) => DoublePerlinNoiseBuilder::get_noise_sampler(
                    &random_config.base_random_deriver,
                    random_config.legacy_random_source,
                    random_config.seed,
                    parameters,
                ),
            })
            .collect();
        let fields = self
            .fields
            .iter()
            .map(|field| match field {
                FieldSpec::EndIslands => Field::EndIslands(EndIsland::new(random_config.seed)),
                FieldSpec::BlendedNoise(data) => {
                    Field::BlendedNoise(InterpolatedNoiseSampler::for_world(data, random_config))
                }
            })
            .collect();
        DensitySampler {
            function: Arc::clone(self),
            noises,
            fields,
            seed: random_config.seed,
            legacy_random_source: random_config.legacy_random_source,
            anchors,
        }
    }
}

impl DensitySampler {
    /// Whether this sampler was bound to the same world as `random_config` and `anchors`.
    #[must_use]
    pub fn is_bound_to(
        &self,
        random_config: &GlobalRandomConfig,
        anchors: VerticalAnchors,
    ) -> bool {
        self.seed == random_config.seed
            && self.legacy_random_source == random_config.legacy_random_source
            && self.anchors == anchors
    }

    #[must_use]
    pub fn sample(&self, x: i32, y: i32, z: i32) -> f32 {
        self.node(&self.function.root, x, y, z)
    }

    #[expect(clippy::too_many_lines)]
    fn node(&self, node: &Node, x: i32, y: i32, z: i32) -> f32 {
        match node {
            Node::Constant(value) | Node::ContextDefault(value) => *value,
            Node::Noise {
                noise,
                xz_scale,
                y_scale,
                shift,
            } => {
                let [shift_x, shift_y, shift_z] = &**shift;
                let noise_x = f64::from(x) * xz_scale + f64::from(self.node(shift_x, x, y, z));
                let noise_y = f64::from(y) * y_scale + f64::from(self.node(shift_y, x, y, z));
                let noise_z = f64::from(z) * xz_scale + f64::from(self.node(shift_z, x, y, z));
                self.noises[*noise].sample(noise_x, noise_y, noise_z)
            }
            Node::Shift { noise, kind } => {
                let noise = &self.noises[*noise];
                let (x, y, z) = (f64::from(x), f64::from(y), f64::from(z));
                let value = match kind {
                    ShiftKind::A => noise.sample(
                        x * SHIFT_COORDINATE_FACTOR,
                        y * 0.0,
                        z * SHIFT_COORDINATE_FACTOR,
                    ),
                    ShiftKind::B => noise.sample(
                        z * SHIFT_COORDINATE_FACTOR,
                        x * SHIFT_COORDINATE_FACTOR,
                        0.0,
                    ),
                    ShiftKind::Xyz => noise.sample(
                        x * SHIFT_COORDINATE_FACTOR,
                        y * SHIFT_COORDINATE_FACTOR,
                        z * SHIFT_COORDINATE_FACTOR,
                    ),
                };
                value * SHIFT_VALUE_FACTOR
            }
            Node::Field(field) => {
                let pos = Vector3::new(x, y, z);
                match &self.fields[*field] {
                    Field::EndIslands(islands) => islands.sample(&pos),
                    Field::BlendedNoise(noise) => noise.sample(&pos),
                }
            }
            Node::DistanceToPoint { point, metric } => metric.compute(
                (point[0] - x) as f32,
                (point[1] - y) as f32,
                (point[2] - z) as f32,
            ),
            Node::Gradient(gradient) => gradient.sample(self.anchors, x, y, z),
            Node::Unary(op, input) => unary(*op, self.node(input, x, y, z)),
            Node::Round {
                op,
                input,
                multiple,
            } => {
                let value = self.node(input, x, y, z);
                if multiple.constant() == Some(1.0) {
                    return round_to_integer(value, *op);
                }
                let multiple = self.node(multiple, x, y, z);
                if multiple == 0.0 {
                    value
                } else {
                    round_to_integer(value / multiple, *op) * multiple
                }
            }
            Node::Binary { op, left, right } => self.binary(*op, left, right, x, y, z),
            Node::Pow { base, exponent } => self.pow(base, exponent, x, y, z),
            Node::Spline(spline) => self.spline(spline, x, y, z),
            Node::Lerp {
                alpha,
                first,
                second,
            } => {
                let alpha = self.node(alpha, x, y, z);
                if alpha == 0.0 {
                    self.node(first, x, y, z)
                } else if alpha == 1.0 {
                    self.node(second, x, y, z)
                } else {
                    lerp(alpha, self.node(first, x, y, z), self.node(second, x, y, z))
                }
            }
            Node::Clamp { input, min, max } => self.node(input, x, y, z).clamp(*min, *max),
            Node::RangeChoice {
                input,
                min_inclusive,
                max_exclusive,
                when_in_range,
                when_out_of_range,
            } => {
                let value = self.node(input, x, y, z);
                if value >= *min_inclusive && value < *max_exclusive {
                    self.node(when_in_range, x, y, z)
                } else {
                    self.node(when_out_of_range, x, y, z)
                }
            }
            Node::IntervalSelect {
                input,
                thresholds,
                functions,
            } => {
                let value = self.node(input, x, y, z);
                let index = thresholds
                    .iter()
                    .position(|threshold| value < *threshold)
                    .unwrap_or(functions.len() - 1);
                self.node(&functions[index], x, y, z)
            }
            Node::Upscale { input, axes } => self.upscale(input, axes, x, y, z),
            Node::Slice {
                axis,
                coordinate,
                input,
            } => match axis {
                Axis::X => self.node(input, *coordinate, y, z),
                Axis::Y => self.node(input, x, *coordinate, z),
                Axis::Z => self.node(input, x, y, *coordinate),
            },
            Node::FindTopSurface {
                density,
                upper_bound,
                lower_bound,
                cell_height,
            } => {
                // Vanilla wraps the search in a slice at y 0.
                let upper_bound = self.node(upper_bound, x, 0, z);
                let top_y = (upper_bound / *cell_height as f32).floor() as i32 * cell_height;
                if top_y <= *lower_bound {
                    return *lower_bound as f32;
                }
                let mut probe_y = top_y;
                while probe_y >= *lower_bound {
                    if self.node(density, x, probe_y, z) > 0.0 {
                        return probe_y as f32;
                    }
                    probe_y -= cell_height;
                }
                *lower_bound as f32
            }
            Node::DomainWarp { input, offsets } => {
                let [offset_x, offset_y, offset_z] = &**offsets;
                let offset_x = self.node(offset_x, x, y, z) as i32;
                let offset_y = self.node(offset_y, x, y, z) as i32;
                let offset_z = self.node(offset_z, x, y, z) as i32;
                self.node(
                    input,
                    x.wrapping_add(offset_x),
                    y.wrapping_add(offset_y),
                    z.wrapping_add(offset_z),
                )
            }
        }
    }

    /// `BinaryFunction.compileSampler`: a constant side takes the specialised sampler.
    fn binary(&self, op: BinaryOp, left: &Node, right: &Node, x: i32, y: i32, z: i32) -> f32 {
        let (left_constant, right_constant) = (left.constant(), right.constant());
        match op {
            BinaryOp::Add => self.node(left, x, y, z) + self.node(right, x, y, z),
            BinaryOp::Sub => match right_constant {
                Some(right) if left_constant.is_none() => self.node(left, x, y, z) + -right,
                _ => self.node(left, x, y, z) - self.node(right, x, y, z),
            },
            BinaryOp::Mul => match (left_constant, right_constant) {
                (Some(left), _) => self.node(right, x, y, z) * left,
                (None, Some(right)) => self.node(left, x, y, z) * right,
                (None, None) => {
                    let left = self.node(left, x, y, z);
                    if left == 0.0 {
                        0.0
                    } else {
                        left * self.node(right, x, y, z)
                    }
                }
            },
            BinaryOp::Div => match (left_constant, right_constant) {
                (Some(left), _) => left / self.node(right, x, y, z),
                (None, Some(right)) => self.node(left, x, y, z) * (1.0 / right),
                (None, None) => {
                    let left = self.node(left, x, y, z);
                    if left == 0.0 {
                        0.0
                    } else {
                        left / self.node(right, x, y, z)
                    }
                }
            },
            BinaryOp::Min => java_min(self.node(left, x, y, z), self.node(right, x, y, z)),
            BinaryOp::Max => java_max(self.node(left, x, y, z), self.node(right, x, y, z)),
        }
    }

    /// `PowFunction.compileSampler`, with its shortcuts for common constant exponents.
    fn pow(&self, base: &Node, exponent: &Node, x: i32, y: i32, z: i32) -> f32 {
        if let Some(base) = base.constant() {
            return f64::from(base).powf(f64::from(self.node(exponent, x, y, z))) as f32;
        }
        let Some(exponent) = exponent.constant() else {
            let base = self.node(base, x, y, z);
            return f64::from(base).powf(f64::from(self.node(exponent, x, y, z))) as f32;
        };
        let base = self.node(base, x, y, z);
        let magnitude = exponent.abs();
        let special = if magnitude == 0.5 {
            unary(UnaryOp::Sqrt, base)
        } else if magnitude == 1.0 {
            base
        } else if magnitude == 2.0 {
            base * base
        } else if magnitude == 3.0 {
            base * base * base
        } else {
            return f64::from(base).powf(f64::from(exponent)) as f32;
        };
        if exponent >= 0.0 {
            special
        } else {
            1.0 / special
        }
    }

    /// `CubicSpline.Multipoint.sample`.
    fn spline(&self, spline: &Spline, x: i32, y: i32, z: i32) -> f32 {
        let (coordinate, locations, values, derivatives) = match spline {
            Spline::Constant(value) => return *value,
            Spline::Multipoint {
                coordinate,
                locations,
                values,
                derivatives,
            } => (coordinate, locations, values, derivatives),
        };
        let input = self.node(coordinate, x, y, z);
        if input.is_nan() {
            return f32::NAN;
        }
        let extend = |index: usize| {
            let value = self.spline(&values[index], x, y, z);
            let derivative = derivatives[index];
            if derivative == 0.0 {
                value
            } else {
                value + derivative * (input - locations[index])
            }
        };
        let last = locations.len() - 1;
        if input <= locations[0] {
            return extend(0);
        }
        if input >= locations[last] {
            return extend(last);
        }
        let mut upper = 1;
        while upper < last && input >= locations[upper] {
            upper += 1;
        }
        let lower = upper - 1;
        let (x1, x2) = (locations[lower], locations[upper]);
        let y1 = self.spline(&values[lower], x, y, z);
        let y2 = self.spline(&values[upper], x, y, z);
        let dx = x2 - x1;
        let dy = y2 - y1;
        let t = (input - x1) / dx;
        let a = derivatives[lower] * dx - dy;
        let b = -derivatives[upper] * dx + dy;
        lerp(t, y1, y2) + t * (1.0 - t) * lerp(t, a, b)
    }

    /// `UpscaleFunction.Sampler.sampleValue`: samples the cells around the point and blends
    /// them along x, then z, then y.
    fn upscale(&self, input: &Node, axes: &[UpscaleAxis; 3], x: i32, y: i32, z: i32) -> f32 {
        let [axis_x, axis_y, axis_z] = *axes;
        let in_cell = [
            floor_mod(x, axis_x.cell_size),
            floor_mod(y, axis_y.cell_size),
            floor_mod(z, axis_z.cell_size),
        ];
        if axes
            .iter()
            .zip(in_cell)
            .all(|(axis, in_cell)| in_cell == 0 && axis.mode.exact_value_on_vertex())
        {
            return self.node(input, x, y, z);
        }
        let min = |block: i32, in_cell: i32, axis: UpscaleAxis| {
            block - in_cell - axis.mode.samples_before() * axis.cell_size
        };
        let (min_x, min_y, min_z) = (
            min(x, in_cell[0], axis_x),
            min(y, in_cell[1], axis_y),
            min(z, in_cell[2], axis_z),
        );
        let (count_x, count_y, count_z) = (
            axis_x.mode.sample_count(),
            axis_y.mode.sample_count(),
            axis_z.mode.sample_count(),
        );
        let mut samples = Vec::with_capacity((count_x * count_y * count_z) as usize);
        for sample_x in 0..count_x {
            for sample_z in 0..count_z {
                for sample_y in 0..count_y {
                    samples.push(self.node(
                        input,
                        min_x + sample_x * axis_x.cell_size,
                        min_y + sample_y * axis_y.cell_size,
                        min_z + sample_z * axis_z.cell_size,
                    ));
                }
            }
        }
        let weights = |axis: UpscaleAxis, in_cell: i32| {
            axis.mode
                .coefficients(in_cell as f32 / axis.cell_size as f32)
        };
        let blend = |weights: &[f32], samples: &[f32], start: usize, stride: usize| {
            weights
                .iter()
                .enumerate()
                .map(|(i, weight)| weight * samples[start + i * stride])
                .reduce(|sum, term| sum + term)
                .unwrap_or_default()
        };
        let stride_x = (count_z * count_y) as usize;
        let weights_x = weights(axis_x, in_cell[0]);
        let along_x: Vec<f32> = (0..stride_x)
            .map(|i| blend(&weights_x, &samples, i, stride_x))
            .collect();
        let stride_z = count_y as usize;
        let weights_z = weights(axis_z, in_cell[2]);
        let along_z: Vec<f32> = (0..stride_z)
            .map(|i| blend(&weights_z, &along_x, i, stride_z))
            .collect();
        blend(&weights(axis_y, in_cell[1]), &along_z, 0, 1)
    }
}

fn unary(op: UnaryOp, value: f32) -> f32 {
    match op {
        UnaryOp::Abs => value.abs(),
        UnaryOp::Square => value * value,
        UnaryOp::Cube => value * value * value,
        UnaryOp::Sqrt => f64::from(value).sqrt() as f32,
        UnaryOp::HalfNegative => leaky(value, 0.5),
        UnaryOp::QuarterNegative => leaky(value, 0.25),
        UnaryOp::Reciprocal => 1.0 / value,
        UnaryOp::Negate => -value,
        UnaryOp::Squeeze => {
            let clamped = value.clamp(-1.0, 1.0);
            clamped / 2.0 - clamped * clamped * clamped / 24.0
        }
        UnaryOp::Log => f64::from(value).ln() as f32,
        UnaryOp::Sign => {
            if value == 0.0 || value.is_nan() {
                value
            } else {
                1.0f32.copysign(value)
            }
        }
    }
}

const fn leaky(value: f32, negative_factor: f32) -> f32 {
    if value > 0.0 {
        value
    } else {
        value * negative_factor
    }
}

/// `RoundFunction.roundToInteger`.
fn round_to_integer(value: f32, op: RoundOp) -> f32 {
    let value = f64::from(value);
    match op {
        RoundOp::Floor => value.floor() as f32,
        // `Math.round(float)` lands on an int.
        RoundOp::Round => (value + 0.5).floor() as i32 as f32,
        RoundOp::Ceil => value.ceil() as f32,
        RoundOp::Truncate => {
            if value > 0.0 {
                value.floor() as f32
            } else {
                value.ceil() as f32
            }
        }
    }
}

/// `Math.min(float, float)`: NaN wins and `-0.0` is less than `0.0`.
fn java_min(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == b {
        if a.is_sign_negative() { a } else { b }
    } else {
        a.min(b)
    }
}

/// `Math.max(float, float)`: NaN wins and `0.0` is greater than `-0.0`.
fn java_max(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == b {
        if a.is_sign_positive() { a } else { b }
    } else {
        a.max(b)
    }
}

#[derive(Default)]
struct Parser {
    noises: Vec<NoiseSpec>,
    fields: Vec<FieldSpec>,
    /// The references being inlined, to catch a function that refers to itself.
    resolving: Vec<String>,
}

type Object = Map<String, Value>;

impl Parser {
    fn function(&mut self, json: &Value) -> Result<Node, String> {
        match json {
            Value::Number(_) => Ok(Node::Constant(noise_value(json)?)),
            Value::String(id) => {
                let id = qualified(id);
                if self.resolving.contains(&id) {
                    return Err(format!("Density function {id} refers to itself"));
                }
                let json = registered(&id)?;
                self.resolving.push(id);
                let node = self.function(&json);
                self.resolving.pop();
                node
            }
            Value::Object(object) => self.typed(object),
            _ => Err(format!("Not a density function: {json}")),
        }
    }

    fn input(&mut self, object: &Object, name: &str) -> Result<Node, String> {
        self.function(required(object, name)?)
    }

    fn boxed(&mut self, object: &Object, name: &str) -> Result<Box<Node>, String> {
        self.input(object, name).map(Box::new)
    }

    fn optional(&mut self, object: &Object, name: &str) -> Result<Node, String> {
        object
            .get(name)
            .map_or(Ok(Node::Constant(0.0)), |json| self.function(json))
    }

    fn noise(&mut self, noise: NoiseSpec) -> usize {
        self.noises.push(noise);
        self.noises.len() - 1
    }

    fn field(&mut self, field: FieldSpec) -> Node {
        self.fields.push(field);
        Node::Field(self.fields.len() - 1)
    }

    #[expect(clippy::too_many_lines)]
    fn typed(&mut self, object: &Object) -> Result<Node, String> {
        let kind = required(object, "type")?
            .as_str()
            .ok_or("Density function type is not a string")?;
        let kind = kind.strip_prefix("minecraft:").unwrap_or(kind);
        let unary_op = match kind {
            "abs" => Some(UnaryOp::Abs),
            "square" => Some(UnaryOp::Square),
            "cube" => Some(UnaryOp::Cube),
            "sqrt" => Some(UnaryOp::Sqrt),
            "half_negative" => Some(UnaryOp::HalfNegative),
            "quarter_negative" => Some(UnaryOp::QuarterNegative),
            "reciprocal" => Some(UnaryOp::Reciprocal),
            "negate" => Some(UnaryOp::Negate),
            "squeeze" => Some(UnaryOp::Squeeze),
            "log" => Some(UnaryOp::Log),
            "sign" => Some(UnaryOp::Sign),
            _ => None,
        };
        if let Some(op) = unary_op {
            return Ok(Node::Unary(op, self.boxed(object, "input")?));
        }
        let round_op = match kind {
            "floor" => Some(RoundOp::Floor),
            "round" => Some(RoundOp::Round),
            "ceil" => Some(RoundOp::Ceil),
            "truncate" => Some(RoundOp::Truncate),
            _ => None,
        };
        if let Some(op) = round_op {
            let input = self.boxed(object, "input")?;
            let multiple = match object.get("multiple") {
                Some(json) => self.function(json)?,
                None => Node::Constant(1.0),
            };
            return Ok(Node::Round {
                op,
                input,
                multiple: Box::new(multiple),
            });
        }
        let binary_op = match kind {
            "add" => Some(BinaryOp::Add),
            "sub" => Some(BinaryOp::Sub),
            "mul" => Some(BinaryOp::Mul),
            "div" => Some(BinaryOp::Div),
            "min" => Some(BinaryOp::Min),
            "max" => Some(BinaryOp::Max),
            _ => None,
        };
        if let Some(op) = binary_op {
            return Ok(Node::Binary {
                op,
                left: self.boxed(object, "left")?,
                right: self.boxed(object, "right")?,
            });
        }
        Ok(match kind {
            "constant" => Node::Constant(noise_value(required(object, "value")?)?),
            "blend_alpha" => Node::ContextDefault(1.0),
            "blend_offset" | "beardifier" => Node::ContextDefault(0.0),
            "noise" => {
                let parameters = noise_parameters(object, "noise")?;
                let xz_scale = number(object, "xz_scale")?;
                let y_scale = number(object, "y_scale")?;
                let shift = Box::new([
                    self.optional(object, "shift_x")?,
                    self.optional(object, "shift_y")?,
                    self.optional(object, "shift_z")?,
                ]);
                Node::Noise {
                    noise: self.noise(NoiseSpec::Density(parameters)),
                    xz_scale,
                    y_scale,
                    shift,
                }
            }
            "shift_a" | "shift_b" | "shift" => {
                let parameters = noise_parameters(object, "noise")?;
                Node::Shift {
                    noise: self.noise(NoiseSpec::Offset(parameters)),
                    kind: match kind {
                        "shift_a" => ShiftKind::A,
                        "shift_b" => ShiftKind::B,
                        _ => ShiftKind::Xyz,
                    },
                }
            }
            "end_outer_islands" => self.field(FieldSpec::EndIslands),
            "old_blended_noise" => {
                let scale = |name| {
                    let value = number(object, name)?;
                    in_range(value, BLENDED_SCALE_RANGE.0, BLENDED_SCALE_RANGE.1, name)
                };
                let data = InterpolatedNoiseSamplerData {
                    xz_scale: scale("xz_scale")?,
                    y_scale: scale("y_scale")?,
                    xz_factor: scale("xz_factor")?,
                    y_factor: scale("y_factor")?,
                    smear_scale_multiplier: in_range(
                        number(object, "smear_scale_multiplier")?,
                        1.0,
                        8.0,
                        "smear_scale_multiplier",
                    )?,
                };
                self.field(FieldSpec::BlendedNoise(data))
            }
            "distance_to_point" => {
                let point = required(object, "point")?
                    .as_array()
                    .filter(|point| point.len() == 3)
                    .ok_or("distance_to_point needs a point of three integers")?
                    .iter()
                    .map(|value| integer(value, "point"))
                    .collect::<Result<Vec<_>, _>>()?;
                let metric = match string(object, "metric")? {
                    "euclidean" => DistanceMetric::Euclidean,
                    "euclidean_squared" => DistanceMetric::EuclideanSquared,
                    "manhattan" => DistanceMetric::Manhattan,
                    "chebyshev" => DistanceMetric::Chebyshev,
                    other => return Err(format!("Unknown distance metric {other}")),
                };
                Node::DistanceToPoint {
                    point: [point[0], point[1], point[2]],
                    metric,
                }
            }
            "gradient" => {
                let axis = axis(object)?;
                let tiling = match object.get("tiling").map(Value::as_str) {
                    None | Some(Some("clamp_to_edge")) => Tiling::ClampToEdge,
                    Some(Some("repeat")) => Tiling::Repeat,
                    Some(Some("mirrored_repeat")) => Tiling::MirroredRepeat,
                    Some(_) => return Err("Unknown gradient tiling".to_string()),
                };
                let from = coordinate(required(object, "from_coordinate")?)?;
                let to = coordinate(required(object, "to_coordinate")?)?;
                if from == to {
                    return Err("from_coordinate cannot be equal to to_coordinate".to_string());
                }
                let absolute = |coordinate| matches!(coordinate, Coordinate::Absolute(_));
                if !(matches!(axis, Axis::Y) || absolute(from) && absolute(to)) {
                    return Err("Cannot use a vertical anchor for an x or z gradient".to_string());
                }
                Node::Gradient(Gradient {
                    axis,
                    tiling,
                    from,
                    to,
                    from_value: noise_value(required(object, "from_value")?)?,
                    to_value: noise_value(required(object, "to_value")?)?,
                })
            }
            "pow" => Node::Pow {
                base: self.boxed(object, "base")?,
                exponent: self.boxed(object, "exponent")?,
            },
            "spline" => Node::Spline(self.spline(required(object, "spline")?)?),
            "lerp" => Node::Lerp {
                alpha: self.boxed(object, "alpha")?,
                first: self.boxed(object, "first")?,
                second: self.boxed(object, "second")?,
            },
            "clamp" => {
                let input = self.boxed(object, "input")?;
                let min = noise_value(required(object, "min")?)?;
                let max = noise_value(required(object, "max")?)?;
                if max < min {
                    return Err(format!(
                        "min ({min}) must be less than or equal to max ({max})"
                    ));
                }
                Node::Clamp { input, min, max }
            }
            "range_choice" => Node::RangeChoice {
                input: self.boxed(object, "input")?,
                min_inclusive: noise_value(required(object, "min_inclusive")?)?,
                max_exclusive: noise_value(required(object, "max_exclusive")?)?,
                when_in_range: self.boxed(object, "when_in_range")?,
                when_out_of_range: self.boxed(object, "when_out_of_range")?,
            },
            "interval_select" => {
                let input = self.boxed(object, "input")?;
                let thresholds = required(object, "thresholds")?
                    .as_array()
                    .ok_or("thresholds is not a list")?
                    .iter()
                    .map(noise_value)
                    .collect::<Result<Vec<_>, _>>()?;
                let functions = required(object, "functions")?
                    .as_array()
                    .ok_or("functions is not a list")?
                    .iter()
                    .map(|json| self.function(json))
                    .collect::<Result<Vec<_>, _>>()?;
                if functions.len() < 2 {
                    return Err("interval_select needs at least two functions".to_string());
                }
                if thresholds.len() != functions.len() - 1 {
                    return Err(format!(
                        "Expected {} thresholds for {} functions, but got {}",
                        functions.len() - 1,
                        functions.len(),
                        thresholds.len()
                    ));
                }
                if !thresholds.is_sorted() {
                    return Err("Threshold values must be ordered from smallest to largest".into());
                }
                Node::IntervalSelect {
                    input,
                    thresholds,
                    functions,
                }
            }
            // Without a sampling context there is nothing to cache or blend with.
            "cache" | "blend_density" => self.input(object, "input")?,
            "upscale" => {
                let input = self.boxed(object, "input")?;
                Node::Upscale {
                    input,
                    axes: [
                        upscale_axis(required(object, "x")?)?,
                        upscale_axis(required(object, "y")?)?,
                        upscale_axis(required(object, "z")?)?,
                    ],
                }
            }
            "slice" => Node::Slice {
                axis: axis(object)?,
                coordinate: integer(required(object, "coordinate")?, "coordinate")?,
                input: self.boxed(object, "input")?,
            },
            "find_top_surface" => {
                let lower_bound = required(object, "lower_bound")?
                    .as_i64()
                    .filter(|bound| (TOP_SURFACE_BOUNDS.0..=TOP_SURFACE_BOUNDS.1).contains(bound))
                    .ok_or("lower_bound is out of range")?;
                let cell_height = required(object, "cell_height")?
                    .as_i64()
                    .filter(|height| (1..=i64::from(i32::MAX)).contains(height))
                    .ok_or("cell_height must be positive")?;
                Node::FindTopSurface {
                    density: self.boxed(object, "density")?,
                    upper_bound: self.boxed(object, "upper_bound")?,
                    lower_bound: lower_bound as i32,
                    cell_height: cell_height as i32,
                }
            }
            "domain_warp" => {
                let input = self.boxed(object, "input")?;
                let offsets = [
                    self.optional(object, "offset_x")?,
                    self.optional(object, "offset_y")?,
                    self.optional(object, "offset_z")?,
                ];
                if offsets.iter().all(Node::is_zero) {
                    return Err(
                        "At least one of offset_x, offset_y, or offset_z must be specified".into(),
                    );
                }
                Node::DomainWarp {
                    input,
                    offsets: Box::new(offsets),
                }
            }
            other => return Err(format!("Unknown density function type {other}")),
        })
    }

    /// `CubicSpline.codec`: a number, or a coordinate with at least one point.
    fn spline(&mut self, json: &Value) -> Result<Spline, String> {
        if json.is_number() {
            return Ok(Spline::Constant(float(json, "spline")?));
        }
        let object = json
            .as_object()
            .ok_or("A spline is a number or an object")?;
        let coordinate = self.boxed(object, "coordinate")?;
        let points = required(object, "points")?
            .as_array()
            .filter(|points| !points.is_empty())
            .ok_or("A spline needs at least one point")?;
        let mut locations = Vec::with_capacity(points.len());
        let mut values = Vec::with_capacity(points.len());
        let mut derivatives = Vec::with_capacity(points.len());
        for point in points {
            let point = point.as_object().ok_or("A spline point is an object")?;
            locations.push(float(required(point, "location")?, "location")?);
            values.push(self.spline(required(point, "value")?)?);
            derivatives.push(float(required(point, "derivative")?, "derivative")?);
        }
        Ok(Spline::Multipoint {
            coordinate,
            locations,
            values,
            derivatives,
        })
    }
}

fn required<'a>(object: &'a Object, name: &str) -> Result<&'a Value, String> {
    object
        .get(name)
        .ok_or_else(|| format!("Missing field {name}"))
}

fn number(object: &Object, name: &str) -> Result<f64, String> {
    required(object, name)?
        .as_f64()
        .ok_or_else(|| format!("{name} is not a number"))
}

fn float(json: &Value, name: &str) -> Result<f32, String> {
    json.as_f64()
        .map(|value| value as f32)
        .ok_or_else(|| format!("{name} is not a number"))
}

fn integer(json: &Value, name: &str) -> Result<i32, String> {
    json.as_i64()
        .and_then(|value| i32::try_from(value).ok())
        .ok_or_else(|| format!("{name} is not an integer"))
}

fn string<'a>(object: &'a Object, name: &str) -> Result<&'a str, String> {
    required(object, name)?
        .as_str()
        .ok_or_else(|| format!("{name} is not a string"))
}

fn in_range(value: f64, min: f64, max: f64, name: &str) -> Result<f64, String> {
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(format!("{name} {value} is outside {min}..={max}"))
    }
}

/// `DensityFunctions.NOISE_VALUE_CODEC`.
fn noise_value(json: &Value) -> Result<f32, String> {
    let value = float(json, "value")?;
    if (-MAX_REASONABLE_NOISE_VALUE..=MAX_REASONABLE_NOISE_VALUE).contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "Value {value} is outside the reasonable noise range"
        ))
    }
}

/// A `NormalNoise` reference. Only the vanilla noises are known: a noise defined inline or by
/// a datapack has no parameters here.
fn noise_parameters(
    object: &Object,
    name: &str,
) -> Result<&'static DoublePerlinNoiseParameters, String> {
    let id = string(object, name)?;
    if id.contains(':') && !id.starts_with("minecraft:") {
        return Err(format!(
            "Unknown noise {id}: only vanilla noises are supported"
        ));
    }
    DoublePerlinNoiseParameters::id_to_parameters(id).ok_or_else(|| format!("Unknown noise {id}"))
}

fn axis(object: &Object) -> Result<Axis, String> {
    match string(object, "axis")? {
        "x" => Ok(Axis::X),
        "y" => Ok(Axis::Y),
        "z" => Ok(Axis::Z),
        other => Err(format!("Unknown axis {other}")),
    }
}

/// `GradientFunction.Coordinate.CODEC`: an absolute coordinate or a `VerticalAnchor`, an
/// object with one key.
fn coordinate(json: &Value) -> Result<Coordinate, String> {
    if json.is_number() {
        return integer(json, "coordinate").map(Coordinate::Absolute);
    }
    let (kind, offset) = json
        .as_object()
        .filter(|object| object.len() == 1)
        .and_then(|object| object.iter().next())
        .ok_or("A gradient coordinate is an integer or a vertical anchor")?;
    let offset = offset
        .as_i64()
        .filter(|offset| (ANCHOR_OFFSET_RANGE.0..=ANCHOR_OFFSET_RANGE.1).contains(offset))
        .ok_or("A vertical anchor's offset is out of range")? as i32;
    let anchor = match kind.as_str() {
        "absolute" => VerticalAnchor::Absolute(offset),
        "above_bottom" => VerticalAnchor::AboveBottom(offset),
        "below_top" => VerticalAnchor::BelowTop(offset),
        "relative_to_sea_level" => VerticalAnchor::RelativeToSeaLevel(offset),
        other => return Err(format!("Unknown vertical anchor {other}")),
    };
    Ok(Coordinate::Anchor(anchor))
}

fn upscale_axis(json: &Value) -> Result<UpscaleAxis, String> {
    let object = json.as_object().ok_or("An upscale axis is an object")?;
    let mode = match string(object, "mode")? {
        "nearest_neighbor" => UpscaleMode::NearestNeighbor,
        "interpolate_linear" => UpscaleMode::InterpolateLinear,
        "interpolate_cosine" => UpscaleMode::InterpolateCosine,
        "interpolate_cubic" => UpscaleMode::InterpolateCubic,
        "b_spline_cubic" => UpscaleMode::BSplineCubic,
        other => return Err(format!("Unknown upscale mode {other}")),
    };
    let cell_size = integer(required(object, "cell_size")?, "cell_size")?;
    if !(1..=64).contains(&cell_size) {
        return Err(format!("Upscale cell size {cell_size} is outside 1..=64"));
    }
    Ok(UpscaleAxis { mode, cell_size })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pumpkin_data::noise_router::{
        BaseNoiseRouters, NETHER_BASE_NOISE_ROUTER, OVERWORLD_BASE_NOISE_ROUTER,
    };
    use serde_json::{Value, json};

    use super::{
        DensityFunction, DensitySampler, VerticalAnchors, register_datapack_density_function,
    };
    use pumpkin_util::math::lerp2;

    use crate::biome::multi_noise::to_long;
    use crate::generation::GlobalRandomConfig;
    use crate::generation::noise::router::multi_noise_sampler::MultiNoiseSampler;
    use crate::generation::noise::router::proto_noise_router::ProtoNoiseRouters;
    use crate::generation::noise::router::surface_height_sampler::{
        SurfaceHeightEstimateSampler, SurfaceHeightSamplerBuilderOptions,
    };

    const OVERWORLD: VerticalAnchors = VerticalAnchors {
        min_y: -64,
        height: 384,
        sea_level: 63,
    };
    const NETHER: VerticalAnchors = VerticalAnchors {
        min_y: 0,
        height: 128,
        sea_level: 32,
    };

    fn noise_router(settings: &str) -> Value {
        let path = format!(
            "{}/../../assets/datapack/data/minecraft/worldgen/noise_settings/{settings}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let json: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        json["noise_router"].clone()
    }

    fn sampler(json: &Value, seed: u64, anchors: VerticalAnchors) -> DensitySampler {
        Arc::new(DensityFunction::parse(json).unwrap())
            .sampler(&GlobalRandomConfig::new(seed, false), anchors)
    }

    fn sample(json: &Value, x: i32, y: i32, z: i32) -> f32 {
        sampler(json, 0, OVERWORLD).sample(x, y, z)
    }

    #[test]
    fn climate_matches_the_compiled_router() {
        let dimensions: [(&str, &BaseNoiseRouters, VerticalAnchors); 2] = [
            ("overworld", &OVERWORLD_BASE_NOISE_ROUTER, OVERWORLD),
            ("nether", &NETHER_BASE_NOISE_ROUTER, NETHER),
        ];
        for (settings, base, anchors) in dimensions {
            let router = noise_router(settings);
            for seed in [0, 123, 13_579] {
                let routers =
                    ProtoNoiseRouters::generate(base, &GlobalRandomConfig::new(seed, false));
                let mut compiled = MultiNoiseSampler::generate(&routers.multi_noise);
                let parameters = [
                    "temperature",
                    "vegetation",
                    "continents",
                    "erosion",
                    "depth",
                    "ridges",
                ]
                .map(|name| sampler(&router[name], seed, anchors));
                for x in (-300..300).step_by(37) {
                    for y in (-16..80).step_by(23) {
                        for z in (-300..300).step_by(41) {
                            let point = compiled.sample(x, y, z);
                            let expected = [
                                point.temperature,
                                point.humidity,
                                point.continentalness,
                                point.erosion,
                                point.depth,
                                point.weirdness,
                            ];
                            let actual = parameters
                                .each_ref()
                                .map(|parameter| to_long(parameter.sample(x << 2, y << 2, z << 2)));
                            assert_eq!(actual, expected, "{settings}, seed {seed}, at {x} {y} {z}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn surface_level_matches_the_surface_estimator() {
        let router = noise_router("overworld");
        for seed in [0, 42] {
            let routers = ProtoNoiseRouters::generate(
                &OVERWORLD_BASE_NOISE_ROUTER,
                &GlobalRandomConfig::new(seed, false),
            );
            let options = SurfaceHeightSamplerBuilderOptions::new(-64, 320, 8);
            let mut compiled =
                SurfaceHeightEstimateSampler::generate(&routers.surface_estimator, &options);
            let preliminary = sampler(
                &json!("minecraft:overworld/preliminary_surface_level"),
                seed,
                OVERWORLD,
            );
            let upscaled = sampler(&router["chunk_surface_level"], seed, OVERWORLD);
            // Aquifers read the preliminary surface at quart positions.
            for x in (-160..160).step_by(4) {
                for z in (-160..160).step_by(12) {
                    assert_eq!(
                        preliminary.sample(x, 0, z) as i32,
                        compiled.estimate_height(x, z),
                        "seed {seed}, at {x} {z}"
                    );
                }
            }
            // Material rules blend the chunk corners, which `chunk_surface_level` upscales.
            for x in (-160..160).step_by(5) {
                for z in (-160..160).step_by(7) {
                    let (chunk_x, chunk_z) = (x & !15, z & !15);
                    let blended = lerp2(
                        f64::from(x & 15) / 16.0,
                        f64::from(z & 15) / 16.0,
                        f64::from(compiled.estimate_height(chunk_x, chunk_z)),
                        f64::from(compiled.estimate_height(chunk_x + 16, chunk_z)),
                        f64::from(compiled.estimate_height(chunk_x, chunk_z + 16)),
                        f64::from(compiled.estimate_height(chunk_x + 16, chunk_z + 16)),
                    );
                    assert_eq!(
                        upscaled.sample(x, 0, z).floor(),
                        blended.floor() as f32,
                        "seed {seed}, at {x} {z}"
                    );
                }
            }
        }
    }

    #[test]
    fn gradient_tiling() {
        let gradient = |tiling: &str| {
            json!({
                "type": "minecraft:gradient",
                "axis": "x",
                "tiling": tiling,
                "from_coordinate": 0,
                "to_coordinate": 10,
                "from_value": 0.0,
                "to_value": 1.0,
            })
        };
        let at = |tiling, x| sample(&gradient(tiling), x, 0, 0);
        assert_eq!(at("clamp_to_edge", -5), 0.0);
        assert_eq!(at("clamp_to_edge", 15), 1.0);
        assert_eq!(at("repeat", 15), 0.5);
        assert_eq!(at("repeat", -3), 0.7);
        assert_eq!(at("mirrored_repeat", 12), 0.8);
        assert_eq!(at("mirrored_repeat", -3), 0.3);
    }

    #[test]
    fn vertical_anchors_resolve_against_the_world() {
        let gradient = json!({
            "type": "minecraft:gradient",
            "axis": "y",
            "from_coordinate": { "above_bottom": 0 },
            "to_coordinate": { "below_top": 0 },
            "from_value": 0.0,
            "to_value": 383.0,
        });
        assert_eq!(sample(&gradient, 0, -64, 0), 0.0);
        assert_eq!(sample(&gradient, 0, 0, 0), 64.0);
        assert_eq!(sampler(&gradient, 0, NETHER).sample(0, 127, 0), 383.0);

        let horizontal = json!({
            "type": "minecraft:gradient",
            "axis": "x",
            "from_coordinate": { "absolute": 0 },
            "to_coordinate": 10,
            "from_value": 0.0,
            "to_value": 1.0,
        });
        assert!(DensityFunction::parse(&horizontal).is_err());
    }

    #[test]
    fn upscale_blends_between_cells() {
        let upscale = |mode: &str| {
            json!({
                "type": "minecraft:upscale",
                "input": {
                    "type": "minecraft:gradient",
                    "axis": "x",
                    "from_coordinate": 0,
                    "to_coordinate": 64,
                    "from_value": 0.0,
                    "to_value": 64.0,
                },
                "x": { "cell_size": 8, "mode": mode },
                "y": { "cell_size": 4, "mode": "nearest_neighbor" },
                "z": { "cell_size": 4, "mode": "interpolate_linear" },
            })
        };
        assert_eq!(sample(&upscale("nearest_neighbor"), 13, 1, 2), 8.0);
        assert_eq!(sample(&upscale("interpolate_linear"), 13, 1, 2), 13.0);
        assert_eq!(sample(&upscale("interpolate_cosine"), 12, 1, 2), 12.0);
        assert_eq!(sample(&upscale("interpolate_cubic"), 16, 0, 0), 16.0);
    }

    #[test]
    fn domain_warp_truncates_its_offsets() {
        let warp = json!({
            "type": "minecraft:domain_warp",
            "input": {
                "type": "minecraft:gradient",
                "axis": "x",
                "from_coordinate": -100,
                "to_coordinate": 100,
                "from_value": -100.0,
                "to_value": 100.0,
            },
            "offset_x": -2.7,
        });
        assert_eq!(sample(&warp, 3, 0, 0), 1.0);

        let without_offset = json!({ "type": "minecraft:domain_warp", "input": 1.0 });
        assert!(DensityFunction::parse(&without_offset).is_err());
    }

    #[test]
    fn references_resolve_through_the_datapack() {
        register_datapack_density_function("parser_test:half", json!(0.5));
        register_datapack_density_function(
            "parser_test:doubled",
            json!({ "type": "minecraft:mul", "left": "parser_test:half", "right": 2.0 }),
        );
        assert_eq!(sample(&json!("parser_test:doubled"), 0, 0, 0), 1.0);

        register_datapack_density_function(
            "parser_test:loop",
            json!({ "type": "minecraft:abs", "input": "parser_test:loop" }),
        );
        assert!(DensityFunction::parse(&json!("parser_test:loop")).is_err());
        assert!(DensityFunction::parse(&json!("parser_test:missing")).is_err());
    }
}
