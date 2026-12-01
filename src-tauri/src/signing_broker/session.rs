//! Broker request admission (design §5.1, §6.6): one signing operation per session, a fresh
//! nonce per preparation attempt, a TTL, single use.
//!
//! [`SigningBroker::acquire`] reserves the session for the whole operation and returns a
//! [`SigningSlot`]; a second acquire for the same session fails with
//! `SIGNATURE_SIGNING_IN_PROGRESS` until the slot is dropped. Each preparation attempt gets a
//! nonce from [`SigningSlot::issue_nonce`] (the broker's, from the OS RNG; the worker only
//! echoes it). [`SigningSlot::redeem`] accepts that nonce exactly once, for the same job,
//! before it expires: replays and foreign nonces are `SIGNATURE_NONCE_REPLAY`, late ones
//! `SIGNATURE_JOB_EXPIRED`.

use super::error::{
    BrokerError, SIGNATURE_JOB_EXPIRED, SIGNATURE_NONCE_REPLAY, SIGNATURE_SIGNING_FAILED,
    SIGNATURE_SIGNING_IN_PROGRESS,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// From nonce issue to redemption: the preparation worker's timeout plus slack.
pub const NONCE_TTL: Duration = Duration::from_secs(300);

struct Pending {
    job_id: String,
    nonce: Option<[u8; 32]>,
    issued_at: Instant,
    ttl: Duration,
    redeemed: bool,
}

#[derive(Default)]
pub struct SigningBroker {
    pending: Arc<Mutex<HashMap<String, Pending>>>,
}

static BROKER: LazyLock<SigningBroker> = LazyLock::new(SigningBroker::default);

/// The process-wide broker.
pub fn broker() -> &'static SigningBroker {
    &BROKER
}

/// Reservation of one session for one signing operation; released on drop.
pub struct SigningSlot {
    pending: Arc<Mutex<HashMap<String, Pending>>>,
    session_id: String,
    job_id: String,
}

fn replay() -> BrokerError {
    BrokerError::new(
        SIGNATURE_NONCE_REPLAY,
        "İmza isteği beklenen tek kullanımlık değerle eşleşmiyor",
    )
}

impl SigningBroker {
    pub fn acquire(&self, session_id: &str, job_id: &str) -> Result<SigningSlot, BrokerError> {
        let mut pending = self.pending.lock();
        if pending.contains_key(session_id) {
            return Err(BrokerError::new(
                SIGNATURE_SIGNING_IN_PROGRESS,
                "Bu belge için başka bir imzalama işlemi sürüyor",
            ));
        }
        pending.insert(
            session_id.to_string(),
            Pending {
                job_id: job_id.to_string(),
                nonce: None,
                issued_at: Instant::now(),
                ttl: NONCE_TTL,
                redeemed: false,
            },
        );
        Ok(SigningSlot {
            pending: Arc::clone(&self.pending),
            session_id: session_id.to_string(),
            job_id: job_id.to_string(),
        })
    }
}

impl SigningSlot {
    /// A new nonce for one preparation attempt; any earlier nonce of this slot is void.
    pub fn issue_nonce(&self) -> Result<String, BrokerError> {
        self.issue_nonce_with_ttl(NONCE_TTL)
    }

    pub fn issue_nonce_with_ttl(&self, ttl: Duration) -> Result<String, BrokerError> {
        let mut nonce = [0u8; 32];
        getrandom::fill(&mut nonce).map_err(|_| {
            BrokerError::new(SIGNATURE_SIGNING_FAILED, "Rastgele değer üretilemedi")
        })?;
        let mut pending = self.pending.lock();
        let entry = pending
            .get_mut(&self.session_id)
            .filter(|entry| entry.job_id == self.job_id)
            .ok_or_else(replay)?;
        entry.nonce = Some(nonce);
        entry.issued_at = Instant::now();
        entry.ttl = ttl;
        entry.redeemed = false;
        Ok(crate::hex_lower(nonce))
    }

    /// Accepts the current nonce once, for this slot's job, before it expires.
    pub fn redeem(&self, job_id: &str, nonce_hex: &str) -> Result<(), BrokerError> {
        let mut pending = self.pending.lock();
        let entry = pending
            .get_mut(&self.session_id)
            .filter(|entry| entry.job_id == self.job_id)
            .ok_or_else(replay)?;
        let expected = entry.nonce.ok_or_else(replay)?;
        let presented = decode_nonce(nonce_hex).ok_or_else(replay)?;
        // Constant-time comparison of the two nonces.
        let difference = expected
            .iter()
            .zip(presented.iter())
            .fold(0u8, |acc, (left, right)| acc | (left ^ right));
        if entry.redeemed || difference != 0 || job_id != self.job_id {
            return Err(replay());
        }
        if entry.issued_at.elapsed() > entry.ttl {
            entry.nonce = None;
            return Err(BrokerError::new(
                SIGNATURE_JOB_EXPIRED,
                "İmza isteğinin süresi doldu",
            ));
        }
        entry.redeemed = true;
        Ok(())
    }
}

impl Drop for SigningSlot {
    fn drop(&mut self) {
        let mut pending = self.pending.lock();
        if pending
            .get(&self.session_id)
            .is_some_and(|entry| entry.job_id == self.job_id)
        {
            pending.remove(&self.session_id);
        }
    }
}

fn decode_nonce(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, [high, low]) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let high = (*high as char).to_digit(16)?;
        let low = (*low as char).to_digit(16)?;
        *out.get_mut(index)? = u8::try_from(high * 16 + low).ok()?;
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn one_operation_per_session_until_the_slot_is_dropped() {
        let broker = SigningBroker::default();
        let slot = broker.acquire("s1", "job-a").unwrap();
        assert_eq!(
            broker.acquire("s1", "job-b").err().map(|e| e.code),
            Some(SIGNATURE_SIGNING_IN_PROGRESS)
        );
        assert!(broker.acquire("s2", "job-c").is_ok());
        drop(slot);
        assert!(broker.acquire("s1", "job-b").is_ok());
    }

    #[test]
    fn a_nonce_is_redeemed_once_for_its_job() {
        let broker = SigningBroker::default();
        let slot = broker.acquire("s1", "job-a").unwrap();
        let nonce = slot.issue_nonce().unwrap();
        assert_eq!(nonce.len(), 64);
        assert_eq!(
            slot.redeem("job-other", &nonce).err().map(|e| e.code),
            Some(SIGNATURE_NONCE_REPLAY)
        );
        let mut wrong = nonce.clone().into_bytes();
        wrong[0] = if wrong[0] == b'0' { b'1' } else { b'0' };
        assert_eq!(
            slot.redeem("job-a", std::str::from_utf8(&wrong).unwrap())
                .err()
                .map(|e| e.code),
            Some(SIGNATURE_NONCE_REPLAY)
        );
        assert_eq!(
            slot.redeem("job-a", "not hex").err().map(|e| e.code),
            Some(SIGNATURE_NONCE_REPLAY)
        );
        slot.redeem("job-a", &nonce).unwrap();
        assert_eq!(
            slot.redeem("job-a", &nonce).err().map(|e| e.code),
            Some(SIGNATURE_NONCE_REPLAY),
            "replay"
        );
        // A new attempt voids the old nonce.
        let second = slot.issue_nonce().unwrap();
        assert_ne!(second, nonce);
        assert_eq!(
            slot.redeem("job-a", &nonce).err().map(|e| e.code),
            Some(SIGNATURE_NONCE_REPLAY)
        );
        slot.redeem("job-a", &second).unwrap();
    }

    #[test]
    fn an_expired_nonce_is_refused() {
        let broker = SigningBroker::default();
        let slot = broker.acquire("s1", "job-a").unwrap();
        let nonce = slot.issue_nonce_with_ttl(Duration::ZERO).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(
            slot.redeem("job-a", &nonce).err().map(|e| e.code),
            Some(SIGNATURE_JOB_EXPIRED)
        );
    }
}
