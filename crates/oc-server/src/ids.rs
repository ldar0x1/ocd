//! Ascending/descending identifiers (spec 02 §3.1), used for the synthetic `server.connected`
//! event id (`evt_` + ascending).

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
/// `lastTimestamp`, `lastTime` (the millisecond encoded in the ID, which runs ahead when one millisecond overflows
/// the 12-bit counter, 2.6.7 #74399) and `counter`.
static STATE: Mutex<(u64, u64, u64)> = Mutex::new((0, 0, 0));

fn advance(state: &mut (u64, u64, u64), ts: u64) -> (u64, u64) {
    let (last_timestamp, last_time, counter) = state;
    if ts < *last_timestamp || ts > *last_time {
        *last_time = ts;
        *counter = 0;
    }
    *last_timestamp = ts;
    if *counter == 0xfff {
        *last_time += 1;
        *counter = 0;
    }
    *counter += 1;
    (*last_time, *counter)
}

/// 26-char id body: 12 hex chars of `(ts_ms << 12) + counter` (low 48 bits) + 14 base62 chars.
pub fn create(descending: bool, timestamp_ms: Option<u64>) -> String {
    let ts = timestamp_ms.unwrap_or_else(|| {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
    });
    let (time, counter) = advance(&mut STATE.lock().unwrap_or_else(|e| e.into_inner()), ts);
    body(descending, time, counter, &mut |n| {
        let mut b = vec![0u8; n];
        rand::fill(&mut b[..]);
        b
    })
}

fn body(descending: bool, ts: u64, counter: u64, random: &mut dyn FnMut(usize) -> Vec<u8>) -> String {
    let mask = 0xFFFF_FFFF_FFFFu64;
    let current = (ts << 12).wrapping_add(counter) & mask;
    let v = if descending { mask - current } else { current };
    let mut out = format!("{v:012x}");
    for b in random(14) {
        out.push(ALPHABET[(b % 62) as usize] as char);
    }
    out
}

/// `evt_` + ascending id.
pub fn event_id() -> String {
    format!("evt_{}", create(false, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        let mut zero = |n| vec![0u8; n];
        assert_eq!(&body(false, 1760000000000, 1, &mut zero)[..12], "9c82cc000001");
        assert_eq!(&body(true, 1760000000000, 1, &mut zero)[..12], "637d33fffffe");
        assert_eq!(body(false, 1, 1, &mut zero).len(), 26);
    }

    /// identifier.test.ts (2.6.7, #74399), on a state of its own.
    #[test]
    fn keeps_order_past_the_counter_and_encodes_an_earlier_timestamp() {
        for descending in [false, true] {
            let mut state = (0, 0, 0);
            let mut zero = |n: usize| vec![0u8; n];
            let ts = 1_800_000_000_000u64;
            let mut mint = |ts| {
                let (time, counter) = advance(&mut state, ts);
                body(descending, time, counter, &mut zero)[..12].to_string()
            };
            let mut ids: Vec<String> = (0..5000).map(|_| mint(ts)).collect();
            ids.extend([mint(ts + 1), mint(ts + 1), mint(ts + 2)]);
            let mut sorted = ids.clone();
            sorted.sort();
            if descending {
                sorted.reverse();
            }
            sorted.dedup();
            assert_eq!(ids, sorted, "descending: {descending}");
        }
        let mut state = (0, 0, 0);
        advance(&mut state, 1_900_000_000_000);
        assert_eq!(advance(&mut state, 1_000), (1_000, 1));
    }

    #[test]
    fn ascending_event_ids() {
        let a = event_id();
        let b = event_id();
        assert!(a.starts_with("evt_") && a.len() == 30);
        assert!(a[4..16] < b[4..16] || a[4..16] == b[4..16]);
    }
}
