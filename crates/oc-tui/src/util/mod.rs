pub mod locale;
pub mod jsonc_edit;
pub mod paths;
pub mod prompt_parse;
pub mod reference_completion;
pub mod session_mention;
pub mod system;
pub mod todo;
pub mod usage_limits;

use parking_lot::Mutex;

const CHARS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const MASK: u64 = 0xFFFF_FFFF_FFFF;
/// `lastTimestamp`, `lastTime` (the millisecond encoded in the ID, which runs ahead when one millisecond overflows
/// the 12-bit counter, 2.6.7 #74399) and `counter`.
static ID_STATE: Mutex<(u64, u64, u64)> = Mutex::new((0, 0, 0));

fn id_advance(state: &mut (u64, u64, u64), ts: u64) -> (u64, u64) {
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

/// Identifier body (`schema/src/identifier.ts`): 12 hex + 14 base62.
pub fn id_body(descending: bool) -> String {
    let ts = locale::now_ms() as u64;
    let (time, counter) = id_advance(&mut ID_STATE.lock(), ts);
    let current = (time << 12).wrapping_add(counter) & MASK;
    let value = if descending { MASK - current } else { current };
    let mut out = format!("{value:012x}");
    let mut bytes = [0u8; 14];
    rand::fill(&mut bytes);
    out.extend(bytes.iter().map(|b| CHARS[(*b % 62) as usize] as char));
    out
}

pub fn session_id() -> String {
    format!("ses_{}", id_body(true))
}

pub fn message_id() -> String {
    format!("msg_{}", id_body(false))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        let a = super::message_id();
        let b = super::message_id();
        assert!(a.starts_with("msg_") && a.len() == 30);
        assert!(a < b);
        let s1 = super::session_id();
        let s2 = super::session_id();
        assert!(s1 > s2);
    }

    /// identifier.test.ts (2.6.7, #74399): the encoded millisecond runs ahead past 4,095 IDs, and an earlier
    /// timestamp is encoded as given.
    #[test]
    fn id_order_past_the_counter() {
        let mut state = (0, 0, 0);
        let ts = 1_800_000_000_000u64;
        let mut keys: Vec<u64> = (0..5000).map(|_| super::id_advance(&mut state, ts)).map(|(t, c)| (t << 12) + c).collect();
        keys.extend([ts + 1, ts + 1, ts + 2].map(|t| super::id_advance(&mut state, t)).map(|(t, c)| (t << 12) + c));
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
        super::id_advance(&mut state, 1_900_000_000_000);
        assert_eq!(super::id_advance(&mut state, 1_000), (1_000, 1));
    }
}
