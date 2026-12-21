use std::num::NonZero;
use std::sync::OnceLock;

use pumpkin_config::MAX_VIEW_DISTANCE;
use pumpkin_util::math::vector2::Vector2;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cylindrical {
    pub center: Vector2<i32>,
    pub view_distance: NonZero<u8>,
}

impl Cylindrical {
    #[must_use]
    pub const fn new(center: Vector2<i32>, view_distance: NonZero<u8>) -> Self {
        Self {
            center,
            view_distance,
        }
    }

    /// The chunks `new` adds, center-out, and the ones it drops; row by row, so a step
    /// touches only the edges.
    #[inline]
    pub fn changed_chunks(
        old: Self,
        new: Self,
    ) -> (
        impl Iterator<Item = Vector2<i32>>,
        impl Iterator<Item = Vector2<i32>>,
    ) {
        let mut loading = new.chunks_outside(old);
        loading.sort_unstable_by_key(|c| new.distance_sqr(*c));
        (loading.into_iter(), old.chunks_outside(new).into_iter())
    }

    fn distance_sqr(self, chunk: Vector2<i32>) -> u64 {
        let dx = u64::from((chunk.x - self.center.x).unsigned_abs());
        let dz = u64::from((chunk.y - self.center.y).unsigned_abs());
        dx * dx + dz * dz
    }

    /// The half width of each row by `|dz|`, cached on first use: one byte a row.
    fn rows(view_distance: u8) -> &'static [u8] {
        static ROWS: [OnceLock<Vec<u8>>; MAX_VIEW_DISTANCE as usize + 1] =
            [const { OnceLock::new() }; MAX_VIEW_DISTANCE as usize + 1];

        let view_distance = view_distance.min(MAX_VIEW_DISTANCE);
        ROWS[usize::from(view_distance)].get_or_init(|| {
            let view = Self::new(
                Vector2::new(0, 0),
                NonZero::new(view_distance).unwrap_or(NonZero::<u8>::MIN),
            );
            let bound = view_distance.saturating_add(1);
            (0..=bound)
                .map_while(|z| {
                    (0..=bound)
                        .rev()
                        .find(|&x| view.is_within_distance(i32::from(x), i32::from(z)))
                })
                .collect()
        })
    }

    /// Row `z`'s chunks in this view, as their first and last x.
    fn row_span(self, z: i32) -> Option<(i32, i32)> {
        let rows = Self::rows(self.view_distance.get());
        let dz = usize::try_from((z - self.center.y).unsigned_abs()).ok()?;
        let half = i32::from(*rows.get(dz)?);
        Some((self.center.x - half, self.center.x + half))
    }

    /// The chunks of this view that `other` lacks.
    fn chunks_outside(self, other: Self) -> Vec<Vector2<i32>> {
        let reach = i32::try_from(Self::rows(self.view_distance.get()).len()).unwrap_or(0) - 1;
        let mut out = Vec::new();
        for z in self.center.y - reach..=self.center.y + reach {
            let Some((start, end)) = self.row_span(z) else {
                continue;
            };
            let row = move |x| Vector2::new(x, z);
            match other.row_span(z) {
                None => out.extend((start..=end).map(row)),
                Some((other_start, other_end)) => {
                    out.extend((start..=end.min(other_start - 1)).map(row));
                    out.extend((start.max(other_end + 1)..=end).map(row));
                }
            }
        }
        out
    }

    #[must_use]
    #[inline]
    pub const fn is_within_distance(&self, x: i32, z: i32) -> bool {
        let vd = self.view_distance.get() as i64;
        if vd == 1 {
            return false;
        }
        let dx = (x - self.center.x).abs() as i64 - 2;
        let dz = (z - self.center.y).abs() as i64 - 2;
        let rel_x = if dx > 0 { dx } else { 0 };
        let rel_z = if dz > 0 { dz } else { 0 };

        let hyp_sqr = rel_x * rel_x + rel_z * rel_z;
        hyp_sqr < vd * vd
    }

    /// One quadrant of the view (`dx, dz >= 0`), center-out, cached on first use; the
    /// other three are its mirror images, so the offsets need no sign.
    fn quadrant(view_distance: u8) -> &'static Quadrant {
        static QUADRANTS: [OnceLock<Quadrant>; MAX_VIEW_DISTANCE as usize + 1] =
            [const { OnceLock::new() }; MAX_VIEW_DISTANCE as usize + 1];

        let view_distance = view_distance.min(MAX_VIEW_DISTANCE);
        QUADRANTS[usize::from(view_distance)].get_or_init(|| {
            let view = Self::new(
                Vector2::new(0, 0),
                NonZero::new(view_distance).unwrap_or(NonZero::<u8>::MIN),
            );
            // `is_within_distance` reaches one past the view distance.
            let bound = view_distance.saturating_add(1);
            let mut offsets = Vec::new();
            for z in 0..=bound {
                for x in 0..=bound {
                    if view.is_within_distance(i32::from(x), i32::from(z)) {
                        offsets.push((x, z));
                    }
                }
            }
            offsets.sort_by_key(|&(x, z)| u32::from(x).pow(2) + u32::from(z).pow(2));
            let chunks = offsets
                .iter()
                .map(|&(x, z)| [1, 2][usize::from(x > 0)] * [1, 2][usize::from(z > 0)])
                .sum();
            Quadrant { offsets, chunks }
        })
    }

    /// Returns an iterator of all chunks within this cylinder, center-out.
    #[inline]
    #[must_use]
    pub fn all_chunks_within(self) -> ViewChunks {
        let quadrant = Self::quadrant(self.view_distance.get());
        ViewChunks {
            center: self.center,
            offsets: quadrant.offsets.iter(),
            current: (0, 0),
            mirror: MIRRORS,
            left: quadrant.chunks,
        }
    }
}

/// [`Cylindrical::quadrant`]: the offsets and how many chunks they mirror to.
struct Quadrant {
    offsets: Vec<(u8, u8)>,
    chunks: usize,
}

/// The four mirror images of an offset: bit 0 flips x, bit 1 flips z.
const MIRRORS: u8 = 4;

/// [`Cylindrical::all_chunks_within`]: each quadrant offset in its mirror images.
pub struct ViewChunks {
    center: Vector2<i32>,
    offsets: std::slice::Iter<'static, (u8, u8)>,
    current: (i32, i32),
    mirror: u8,
    left: usize,
}

impl Iterator for ViewChunks {
    type Item = Vector2<i32>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.mirror == MIRRORS {
                let &(x, z) = self.offsets.next()?;
                self.current = (i32::from(x), i32::from(z));
                self.mirror = 0;
            }
            let (x, z) = self.current;
            let (flip_x, flip_z) = (self.mirror & 1 != 0, self.mirror & 2 != 0);
            self.mirror += 1;
            // An offset on an axis is its own mirror image there.
            if (flip_x && x == 0) || (flip_z && z == 0) {
                continue;
            }
            self.left -= 1;
            return Some(Vector2::new(
                self.center.x + if flip_x { -x } else { x },
                self.center.y + if flip_z { -z } else { z },
            ));
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl ExactSizeIterator for ViewChunks {}

#[cfg(test)]
mod test {

    use std::collections::HashSet;
    use std::num::NonZero;

    use super::Cylindrical;
    use pumpkin_util::math::vector2::Vector2;

    #[test]
    fn large_view_tracks_the_outer_edge_when_moving() {
        let distance = NonZero::new(64).unwrap();
        let old = Cylindrical::new(Vector2::new(0, 0), distance);
        let new = Cylindrical::new(Vector2::new(1, 0), distance);
        let (mut loading, mut unloading) = Cylindrical::changed_chunks(old, new);
        assert!(loading.any(|pos| pos == Vector2::new(66, 0)));
        assert!(unloading.any(|pos| pos == Vector2::new(-65, 0)));
    }

    #[test]
    fn mirrored_quadrants_are_the_whole_view_once() {
        for distance in [2, 12, 64, 127, 128] {
            let view = Cylindrical::new(Vector2::new(5, -7), NonZero::new(distance).unwrap());
            let chunks: Vec<_> = view.all_chunks_within().collect();
            let unique: HashSet<_> = chunks.iter().map(|c| (c.x, c.y)).collect();
            let bound = i32::from(distance) + 2;
            let expected = (-bound..=bound)
                .flat_map(|z| (-bound..=bound).map(move |x| (5 + x, -7 + z)))
                .filter(|&(x, z)| view.is_within_distance(x, z))
                .count();
            assert_eq!(chunks.len(), unique.len(), "{distance}");
            assert_eq!(unique.len(), expected, "{distance}");
            assert_eq!(view.all_chunks_within().len(), expected, "{distance}");
        }
    }

    #[test]
    fn row_spans_change_the_same_chunks_as_the_circle() {
        let view = |x, z, d| Cylindrical::new(Vector2::new(x, z), NonZero::new(d).unwrap());
        let moves = [
            (view(0, 0, 128), view(1, 0, 128)),
            (view(0, 0, 12), view(-3, 2, 12)),
            (view(0, 0, 32), view(500, -40, 32)),
            (view(0, 0, 12), view(0, 0, 128)),
            (view(4, 4, 128), view(4, 4, 2)),
        ];
        for (old, new) in moves {
            let (loading, unloading) = Cylindrical::changed_chunks(old, new);
            let loading: Vec<_> = loading.collect();
            let mut expected: Vec<_> = new
                .all_chunks_within()
                .filter(|c| !old.is_within_distance(c.x, c.y))
                .collect();
            let mut sorted = loading.clone();
            sorted.sort_unstable_by_key(|c| (c.x, c.y));
            expected.sort_unstable_by_key(|c| (c.x, c.y));
            assert_eq!(sorted, expected);
            assert!(loading.is_sorted_by_key(|c| new.distance_sqr(*c)));
            let mut unloading: Vec<_> = unloading.collect();
            let mut expected: Vec<_> = old
                .all_chunks_within()
                .filter(|c| !new.is_within_distance(c.x, c.y))
                .collect();
            unloading.sort_unstable_by_key(|c| (c.x, c.y));
            expected.sort_unstable_by_key(|c| (c.x, c.y));
            assert_eq!(unloading, expected);
        }
    }

    #[test]
    fn bounds() {
        let mut cylinder = Cylindrical::new(Vector2::new(0, 0), NonZero::new(1).unwrap());

        for view_distance in 1..=32 {
            cylinder.view_distance = NonZero::new(view_distance).unwrap();
            let bound = view_distance as i32 + 1;

            for chunk in cylinder.all_chunks_within() {
                assert!(chunk.x >= -bound && chunk.x <= bound);
                assert!(chunk.y >= -bound && chunk.y <= bound);
            }

            for x in (-bound - 2)..=(bound + 2) {
                for z in (-bound - 2)..=(bound + 2) {
                    if cylinder.is_within_distance(x, z) {
                        assert!(x >= -bound && x <= bound);
                        assert!(z >= -bound && z <= bound);
                    }
                }
            }
        }
    }

    #[test]
    fn all_chunks_within_capacity_estimation() {
        let mut cylinder = Cylindrical::new(Vector2::new(0, 0), NonZero::new(1).unwrap());

        for distance in 1..=64 {
            cylinder.view_distance = NonZero::new(distance).unwrap();
            let chunks = cylinder.all_chunks_within();
            let estimated_capacity = ((distance as usize + 3).pow(2) * 3167) >> 10;

            assert!(estimated_capacity >= chunks.len(),);
        }
    }
}
