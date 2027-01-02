//! How far a block change can matter to a mob that follows a path.

use crate::world::World;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use std::sync::atomic::Ordering;

impl World {
    #[must_use]
    pub(crate) fn navigation_path_reach(end: BlockPos, pos: Vector3<f64>, nodes: u32) -> u32 {
        let dist = end.0.to_f64().squared_distance_to_vec(&pos).sqrt();
        ((dist * 0.5 + f64::from(nodes)).ceil() as u32).saturating_add(2)
    }

    #[must_use]
    pub(in crate::world) fn current_navigation_path_reach(&self) -> u32 {
        self.max_navigation_path_reach.load(Ordering::Acquire) as u32
    }

    pub(crate) fn record_navigation_path_reach(&self, reach: u32) {
        let _ = self.max_navigation_path_reach.try_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |current| {
                let live = current as u32;
                let scanning = (current >> 32) as u32;
                if reach <= live && (scanning == 0 || reach <= scanning) {
                    return None;
                }
                let during_scan = if scanning == 0 {
                    0
                } else {
                    scanning.max(reach)
                };
                Some((u64::from(during_scan) << 32) | u64::from(live.max(reach)))
            },
        );
    }

    pub(in crate::world) fn recompute_navigation_path_reach(&self, reaches: impl FnOnce() -> u32) {
        // Every installed path has at least two blocks of padding, so one marks an empty scan.
        self.max_navigation_path_reach
            .fetch_or(1 << 32, Ordering::AcqRel);
        let scanned = reaches();
        self.max_navigation_path_reach
            .update(Ordering::AcqRel, Ordering::Acquire, |current| {
                let concurrent = (current >> 32) as u32;
                u64::from(if concurrent == 1 {
                    scanned
                } else {
                    scanned.max(concurrent)
                })
            });
    }
}
