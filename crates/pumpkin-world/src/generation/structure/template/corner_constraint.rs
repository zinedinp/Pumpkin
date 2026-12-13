//! `CornerConstraint`: a structure pool element only places where a density function, sampled
//! at the corners of its bounding box, agrees.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use pumpkin_util::math::{block_box::BlockBox, vector3::Vector3};
use serde::{Deserialize, Deserializer, de::Error as _};
use serde_json::Value;

use crate::generation::{
    GlobalRandomConfig,
    noise::datapack_density::{DensityFunction, DensitySampler, VerticalAnchors},
};

/// The world a corner constraint samples in: vanilla's `RandomState` and the bounds vertical
/// anchors resolve against.
#[derive(Clone, Copy)]
pub struct CornerSampling<'a> {
    pub random_config: &'a GlobalRandomConfig,
    pub anchors: VerticalAnchors,
}

/// `CornerConstraint`: every predicate has to pass.
pub struct CornerConstraint {
    density_predicates: Vec<DensityPredicate>,
}

impl CornerConstraint {
    #[must_use]
    pub fn test(&self, bounding_box: &BlockBox, sampling: CornerSampling) -> bool {
        self.density_predicates
            .iter()
            .all(|predicate| predicate.test(bounding_box, sampling))
    }
}

/// `CornersToCheck`.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum CornersToCheck {
    Top,
    Bottom,
    #[default]
    All,
}

/// `CornerConstraint.DensityPredicate`.
struct DensityPredicate {
    /// Parsed on first use: the functions it references may come from a datapack loaded
    /// after the pool.
    density_function: Value,
    function: OnceLock<Option<Arc<DensityFunction>>>,
    samplers: Mutex<Vec<Arc<DensitySampler>>>,
    acceptable_density: (f64, f64),
    padding: i32,
    corners: CornersToCheck,
    required_corners: (i32, i32),
}

impl DensityPredicate {
    fn test(&self, bounding_box: &BlockBox, sampling: CornerSampling) -> bool {
        let Some(sampler) = self.sampler(sampling) else {
            return false;
        };
        let padded = bounding_box.expand(self.padding, self.padding, self.padding);
        let corners = corners(&padded, self.corners);
        let (min_required, max_required) = self.required_corners;
        let (min_density, max_density) = self.acceptable_density;
        let total = corners.len() as i32;
        let mut accepted = 0;
        for (checked, corner) in (1..).zip(corners) {
            let density = f64::from(sampler.sample(corner.x, corner.y, corner.z));
            if (min_density..=max_density).contains(&density) {
                accepted += 1;
                if accepted > max_required {
                    return false;
                }
            }
            if accepted + (total - checked) < min_required {
                return false;
            }
        }
        true
    }

    fn sampler(&self, sampling: CornerSampling) -> Option<Arc<DensitySampler>> {
        let function = self
            .function
            .get_or_init(|| match DensityFunction::parse(&self.density_function) {
                Ok(function) => Some(Arc::new(function)),
                Err(e) => {
                    tracing::error!("Invalid corner_constraint density function: {e}");
                    None
                }
            })
            .as_ref()?;
        let mut samplers = self.samplers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(sampler) = samplers
            .iter()
            .find(|sampler| sampler.is_bound_to(sampling.random_config, sampling.anchors))
        {
            return Some(Arc::clone(sampler));
        }
        let sampler = Arc::new(function.sampler(sampling.random_config, sampling.anchors));
        samplers.push(Arc::clone(&sampler));
        Some(sampler)
    }
}

/// `BoundingBox.forAllCorners`, `forAllTopCorners` and `forAllBottomCorners`, in their order.
fn corners(bounding_box: &BlockBox, corners: CornersToCheck) -> Vec<Vector3<i32>> {
    let (min, max) = (bounding_box.min, bounding_box.max);
    let layer = |y| {
        [
            Vector3::new(max.x, y, max.z),
            Vector3::new(min.x, y, max.z),
            Vector3::new(max.x, y, min.z),
            Vector3::new(min.x, y, min.z),
        ]
    };
    match corners {
        CornersToCheck::Top => layer(max.y).to_vec(),
        CornersToCheck::Bottom => layer(min.y).to_vec(),
        CornersToCheck::All => {
            let (top, bottom) = (layer(max.y), layer(min.y));
            vec![
                top[0], top[1], bottom[0], bottom[1], top[2], top[3], bottom[2], bottom[3],
            ]
        }
    }
}

/// `InclusiveRange.codec`: one value, a `[min, max]` list, or a `min_inclusive` and
/// `max_inclusive` object.
#[derive(Deserialize)]
#[serde(untagged)]
enum RawRange<T> {
    Value(T),
    List(Vec<T>),
    Object { min_inclusive: T, max_inclusive: T },
}

impl<T: Copy + PartialOrd + std::fmt::Display> RawRange<T> {
    fn bounds(self) -> Result<(T, T), String> {
        let (min, max) = match self {
            Self::Value(value) => (value, value),
            Self::List(list) => match list[..] {
                [min, max] => (min, max),
                _ => return Err(format!("A range list has two values, not {}", list.len())),
            },
            Self::Object {
                min_inclusive,
                max_inclusive,
            } => (min_inclusive, max_inclusive),
        };
        if min <= max {
            Ok((min, max))
        } else {
            Err(format!(
                "min_inclusive ({min}) must be less than or equal to max_inclusive ({max})"
            ))
        }
    }
}

#[derive(Deserialize)]
struct RawPredicate {
    density_function: Value,
    acceptable_density: RawRange<f64>,
    #[serde(default)]
    padding: i32,
    #[serde(default)]
    corners: CornersToCheck,
    required_corners: RawRange<i32>,
}

impl TryFrom<RawPredicate> for DensityPredicate {
    type Error = String;

    fn try_from(raw: RawPredicate) -> Result<Self, String> {
        if !(0..=8).contains(&raw.padding) {
            return Err(format!("padding {} is outside 0..=8", raw.padding));
        }
        let required_corners = raw.required_corners.bounds()?;
        if required_corners.0 < 1 || required_corners.1 > 8 {
            return Err("required_corners has to stay within 1..=8".to_string());
        }
        if raw.corners != CornersToCheck::All && required_corners.1 > 4 {
            return Err(
                "The number of required corners must be at most 4 for top or bottom corners"
                    .to_string(),
            );
        }
        Ok(Self {
            density_function: raw.density_function,
            function: OnceLock::new(),
            samplers: Mutex::new(Vec::new()),
            acceptable_density: raw.acceptable_density.bounds()?,
            padding: raw.padding,
            corners: raw.corners,
            required_corners,
        })
    }
}

impl<'de> Deserialize<'de> for CornerConstraint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Vec::<RawPredicate>::deserialize(deserializer)?;
        if !(1..=10).contains(&raw.len()) {
            return Err(D::Error::custom(format!(
                "A corner_constraint has 1 to 10 predicates, not {}",
                raw.len()
            )));
        }
        let density_predicates = raw
            .into_iter()
            .map(DensityPredicate::try_from)
            .collect::<Result<_, _>>()
            .map_err(D::Error::custom)?;
        Ok(Self { density_predicates })
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_util::math::block_box::BlockBox;
    use serde_json::{Value, json};

    use super::{CornerConstraint, CornerSampling};
    use crate::generation::{GlobalRandomConfig, noise::datapack_density::VerticalAnchors};

    /// A predicate on a density that equals the block's y.
    fn predicate(fields: &Value) -> Value {
        let mut predicate = json!({
            "density_function": {
                "type": "minecraft:gradient",
                "axis": "y",
                "from_coordinate": -64,
                "to_coordinate": 320,
                "from_value": -64.0,
                "to_value": 320.0,
            },
            "acceptable_density": [0.0, 1000.0],
            "required_corners": [1, 8],
        });
        predicate
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        predicate
    }

    fn parse(fields: &Value) -> Result<CornerConstraint, serde_json::Error> {
        serde_json::from_value(json!([predicate(fields)]))
    }

    fn passes(fields: &Value, bounding_box: &BlockBox) -> bool {
        let random_config = GlobalRandomConfig::new(0, false);
        let sampling = CornerSampling {
            random_config: &random_config,
            anchors: VerticalAnchors {
                min_y: -64,
                height: 384,
                sea_level: 63,
            },
        };
        parse(fields).unwrap().test(bounding_box, sampling)
    }

    #[test]
    fn counts_the_corners_inside_the_range() {
        // The top four corners sit above y 0, the bottom four below it.
        let straddling = BlockBox::new(0, -10, 0, 5, 10, 5);
        assert!(passes(&json!({ "required_corners": 4 }), &straddling));
        assert!(!passes(&json!({ "required_corners": [5, 8] }), &straddling));
        assert!(!passes(&json!({ "required_corners": [1, 3] }), &straddling));
        assert!(passes(
            &json!({ "corners": "top", "required_corners": 4 }),
            &straddling
        ));
        assert!(!passes(
            &json!({ "corners": "bottom", "required_corners": [1, 4] }),
            &straddling
        ));
        assert!(!passes(
            &json!({ "acceptable_density": { "min_inclusive": 11.0, "max_inclusive": 20.0 } }),
            &straddling
        ));
    }

    #[test]
    fn padding_grows_the_box() {
        let above_zero = BlockBox::new(0, 1, 0, 5, 10, 5);
        assert!(passes(&json!({ "required_corners": 8 }), &above_zero));
        assert!(!passes(
            &json!({ "padding": 2, "required_corners": 8 }),
            &above_zero
        ));
    }

    #[test]
    fn rejects_what_the_vanilla_codec_rejects() {
        assert!(serde_json::from_value::<CornerConstraint>(json!([])).is_err());
        assert!(parse(&json!({ "padding": 9 })).is_err());
        assert!(parse(&json!({ "required_corners": [0, 4] })).is_err());
        assert!(parse(&json!({ "required_corners": [1, 9] })).is_err());
        assert!(parse(&json!({ "acceptable_density": [2.0, 1.0] })).is_err());
        assert!(parse(&json!({ "corners": "top", "required_corners": [1, 5] })).is_err());
        assert!(parse(&json!({ "corners": "top", "required_corners": [1, 4] })).is_ok());
    }
}
