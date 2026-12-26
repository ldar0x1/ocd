//! Identifier generation (`schema/src/identifier.ts`), bit-exact with the original,
//! including the 48-bit truncation.

use parking_lot::Mutex;

const CHARS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const MASK: u64 = 0xFFFF_FFFF_FFFF;

/// `lastTimestamp`, `lastTime` and `counter`. `lastTime` is the millisecond encoded in the ID: it runs ahead of
/// `lastTimestamp` when one millisecond mints more IDs than the 12-bit counter holds, so the counter never spills into
/// the timestamp bits of an ID from a later millisecond (2.6.7, #74399).
static STATE: Mutex<(u64, u64, u64)> = Mutex::new((0, 0, 0));

/// Advances the generator state for `ts` and returns the encoded millisecond and counter.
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

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 26-char body: 12 lowercase hex + 14 base62.
pub fn create(descending: bool, timestamp: Option<u64>) -> String {
    create_in(&mut STATE.lock(), descending, timestamp.unwrap_or_else(now_ms))
}

fn create_in(state: &mut (u64, u64, u64), descending: bool, ts: u64) -> String {
    let (time, counter) = advance(state, ts);
    let current = (time << 12).wrapping_add(counter) & MASK;
    let value = if descending { MASK - current } else { current };
    let mut out = format!("{value:012x}");
    let mut bytes = [0u8; 14];
    rand::fill(&mut bytes);
    out.extend(bytes.iter().map(|b| CHARS[(*b % 62) as usize] as char));
    out
}

pub fn ascending(prefix: &str) -> String {
    format!("{prefix}_{}", create(false, None))
}

pub fn descending(prefix: &str) -> String {
    format!("{prefix}_{}", create(true, None))
}

pub fn session() -> String {
    descending("ses")
}
pub fn message() -> String {
    ascending("msg")
}
pub fn event() -> String {
    ascending("evt")
}
pub fn workspace() -> String {
    ascending("wrk")
}
pub fn permission() -> String {
    ascending("per")
}
pub fn permission_saved() -> String {
    ascending("psv")
}
pub fn credential() -> String {
    ascending("cred")
}
pub fn connection() -> String {
    ascending("con")
}
pub fn shell() -> String {
    ascending("sh")
}
pub fn pty() -> String {
    ascending("pty")
}
pub fn form() -> String {
    ascending("frm")
}
pub fn tool_output() -> String {
    ascending("tool")
}

/// `SessionMessage.ID.fromEvent`: `evt_` → `msg_`.
pub fn message_from_event(event_id: &str) -> String {
    match event_id.strip_prefix("evt_") {
        Some(rest) => format!("msg_{rest}"),
        None => event_id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_reference_values() {
        let mut state = (0, 0, 0);
        // Verified against the TS implementation: ts=1760000000000, counter=1.
        let a = create_in(&mut state, false, 1_760_000_000_000);
        assert_eq!(&a[..12], "9c82cc000001");
        let d = create_in(&mut state, true, 1_760_000_000_001);
        // counter resets on a new timestamp
        assert_eq!(&d[..12], format!("{:012x}", MASK - (((1_760_000_000_001u64) << 12) + 1 & MASK)));
        assert_eq!(a.len(), 26);
    }

    // identifier.test.ts (2.6.7, #74399), on a state of its own so parallel tests can't interleave.
    #[test]
    fn keeps_order_when_one_millisecond_mints_more_than_4096_ids() {
        for descending in [false, true] {
            let mut state = (0, 0, 0);
            let timestamp = 1_800_000_000_000 + if descending { 10 } else { 0 };
            let mut ids: Vec<String> = (0..5000).map(|_| create_in(&mut state, descending, timestamp)).collect();
            ids.push(create_in(&mut state, descending, timestamp + 1));
            ids.push(create_in(&mut state, descending, timestamp + 1));
            ids.push(create_in(&mut state, descending, timestamp + 2));
            let ids: Vec<String> = ids.into_iter().map(|id| id[..12].to_string()).collect();
            let mut sorted = ids.clone();
            sorted.sort();
            if descending {
                sorted.reverse();
            }
            assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), ids.len());
            assert_eq!(ids, sorted, "descending: {descending}");
        }
    }

    #[test]
    fn encodes_an_explicit_earlier_timestamp_as_that_timestamp() {
        let mut state = (0, 0, 0);
        create_in(&mut state, false, 1_900_000_000_000);
        assert_eq!(&create_in(&mut state, false, 1_000)[..12], format!("{:012x}", 1_000u64 * 0x1000 + 1));
    }
}
