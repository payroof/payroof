//! Throttle for warnings that would otherwise repeat with every request.
use std::{collections::HashMap, sync::Mutex};

const EVERY: i64 = 3_600;

#[derive(Default)]
pub struct Warnings(Mutex<HashMap<String, i64>>);
impl Warnings {
    /// Whether the warning `key` is due: not given in the last hour.
    pub fn due(&self, key: &str, now: i64) -> bool {
        let mut given = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if given.get(key).is_some_and(|at| now - at < EVERY) {
            return false;
        }
        given.insert(key.to_owned(), now);
        true
    }
}
