use std::collections::BTreeMap;
use std::time::SystemTime;

use crate::Error;

/// Maps Grafeo epoch IDs to wall-clock timestamps.
///
/// Grafeo's CDC is epoch-based (internal sequence numbers), not wall-clock-based.
/// This map bridges the gap by recording `(epoch, SystemTime)` pairs at mutation
/// boundaries, enabling conversion of time-range queries into epoch ranges for
/// Grafeo's `changes_between()` API.
///
/// Epochs and timestamps are assumed to be monotonically increasing.
#[derive(Debug, Clone)]
pub struct EpochTimestampMap {
    map: BTreeMap<u64, SystemTime>,
}

impl EpochTimestampMap {
    /// Creates an empty epoch-to-timestamp map.
    pub fn new() -> Self {
        Self {
            map: BTreeMap::new(),
        }
    }

    /// Records an epoch-to-timestamp pair. First-write-wins: if the epoch
    /// already has a recorded timestamp, the existing value is preserved.
    pub fn record(&mut self, epoch: u64, timestamp: SystemTime) {
        self.map.entry(epoch).or_insert(timestamp);
    }

    /// Returns the timestamp for the given epoch, if recorded.
    pub fn get(&self, epoch: u64) -> Option<&SystemTime> {
        self.map.get(&epoch)
    }

    /// Returns the number of recorded epoch-to-timestamp pairs.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Returns `true` if no epochs have been recorded.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Returns the earliest recorded `(epoch, timestamp)` pair.
    pub fn earliest(&self) -> Option<(u64, &SystemTime)> {
        self.map.iter().next().map(|(&k, v)| (k, v))
    }

    /// Returns the latest recorded `(epoch, timestamp)` pair.
    pub fn latest(&self) -> Option<(u64, &SystemTime)> {
        self.map.iter().next_back().map(|(&k, v)| (k, v))
    }

    /// Converts a wall-clock time range into an epoch range.
    ///
    /// Returns:
    /// - `Err(EmptyTimestampMap)` if no epochs have been recorded.
    /// - `Ok(None)` if no recorded epochs fall within `[from, to]`.
    /// - `Ok(Some((start_epoch, end_epoch)))` with the bounding epochs.
    ///
    /// The returned epoch range is suitable for passing to Grafeo's
    /// `changes_between(start_epoch, end_epoch)`.
    pub fn epoch_range_for_time_range(
        &self,
        from: SystemTime,
        to: SystemTime,
    ) -> crate::Result<Option<(u64, u64)>> {
        if self.map.is_empty() {
            return Err(Error::EmptyTimestampMap);
        }

        // Find the first epoch whose timestamp >= from.
        let start = self.map.iter().find(|(_, ts)| **ts >= from).map(|(&k, _)| k);

        // Find the last epoch whose timestamp <= to.
        let end = self
            .map
            .iter()
            .rev()
            .find(|(_, ts)| **ts <= to)
            .map(|(&k, _)| k);

        match (start, end) {
            (Some(s), Some(e)) if s <= e => Ok(Some((s, e))),
            _ => Ok(None),
        }
    }
}

impl Default for EpochTimestampMap {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn base_time() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    fn time_at(offset_secs: u64) -> SystemTime {
        base_time() + Duration::from_secs(offset_secs)
    }

    #[test]
    fn new_map_is_empty() {
        let map = EpochTimestampMap::new();
        assert!(map.is_empty());
        assert_eq!(map.len(), 0);
        assert!(map.get(1).is_none());
        assert!(map.earliest().is_none());
        assert!(map.latest().is_none());
    }

    #[test]
    fn default_is_empty() {
        let map = EpochTimestampMap::default();
        assert!(map.is_empty());
    }

    #[test]
    fn record_and_get() {
        let mut map = EpochTimestampMap::new();
        let t1 = time_at(10);
        map.record(1, t1);

        assert_eq!(map.len(), 1);
        assert!(!map.is_empty());
        assert_eq!(map.get(1), Some(&t1));
        assert!(map.get(99).is_none());
    }

    #[test]
    fn record_is_first_write_wins() {
        let mut map = EpochTimestampMap::new();
        let t1 = time_at(10);
        let t2 = time_at(20);

        map.record(1, t1);
        map.record(1, t2);

        assert_eq!(map.get(1), Some(&t1));
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn earliest_and_latest() {
        let mut map = EpochTimestampMap::new();
        let t1 = time_at(10);
        let t2 = time_at(20);
        let t3 = time_at(30);

        map.record(5, t1);
        map.record(10, t2);
        map.record(15, t3);

        let (epoch, ts) = map.earliest().unwrap();
        assert_eq!(epoch, 5);
        assert_eq!(*ts, t1);

        let (epoch, ts) = map.latest().unwrap();
        assert_eq!(epoch, 15);
        assert_eq!(*ts, t3);
    }

    #[test]
    fn time_range_empty_map_returns_error() {
        let map = EpochTimestampMap::new();
        let result = map.epoch_range_for_time_range(time_at(0), time_at(100));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("no epochs recorded"));
    }

    #[test]
    fn time_range_exact_match() {
        let mut map = EpochTimestampMap::new();
        let t1 = time_at(10);
        let t2 = time_at(20);
        let t3 = time_at(30);

        map.record(1, t1);
        map.record(2, t2);
        map.record(3, t3);

        let range = map.epoch_range_for_time_range(t1, t3).unwrap();
        assert_eq!(range, Some((1, 3)));
    }

    #[test]
    fn time_range_partial_overlap() {
        let mut map = EpochTimestampMap::new();
        map.record(1, time_at(10));
        map.record(2, time_at(20));
        map.record(3, time_at(30));
        map.record(4, time_at(40));

        // Query covers epochs 2 and 3 only.
        let range = map
            .epoch_range_for_time_range(time_at(20), time_at(30))
            .unwrap();
        assert_eq!(range, Some((2, 3)));
    }

    #[test]
    fn time_range_no_overlap_before() {
        let mut map = EpochTimestampMap::new();
        map.record(5, time_at(50));
        map.record(6, time_at(60));

        // Query entirely before recorded epochs.
        let range = map
            .epoch_range_for_time_range(time_at(10), time_at(20))
            .unwrap();
        assert_eq!(range, None);
    }

    #[test]
    fn time_range_no_overlap_after() {
        let mut map = EpochTimestampMap::new();
        map.record(1, time_at(10));
        map.record(2, time_at(20));

        // Query entirely after recorded epochs.
        let range = map
            .epoch_range_for_time_range(time_at(50), time_at(60))
            .unwrap();
        assert_eq!(range, None);
    }

    #[test]
    fn time_range_wider_than_all_epochs() {
        let mut map = EpochTimestampMap::new();
        map.record(3, time_at(30));
        map.record(7, time_at(70));

        // Query range covers all epochs with margin.
        let range = map
            .epoch_range_for_time_range(time_at(0), time_at(100))
            .unwrap();
        assert_eq!(range, Some((3, 7)));
    }

    #[test]
    fn time_range_single_epoch() {
        let mut map = EpochTimestampMap::new();
        let t = time_at(50);
        map.record(42, t);

        let range = map.epoch_range_for_time_range(t, t).unwrap();
        assert_eq!(range, Some((42, 42)));
    }
}
