//! An append-only spend ledger.
//!
//! Every payment is written here **before** it is signed, and every later fact about it is appended
//! as a new record rather than an edit. Two properties matter and both are tested:
//!
//! 1. **Nothing is signed that is not already on disk.** A crash between the write and the signature
//!    leaves a `pending` row the next run can see; the reverse order would leave a live authorization
//!    nobody knows about.
//! 2. **A `(rail, from, nonce)` triple is unique.** The nonce is what makes a signature single-use
//!    on chain, so reusing one is either a lost payment or a double spend — this ledger makes the
//!    second one impossible to write, not merely unlikely.
//!
//! The format is JSON Lines: one record per line, readable with `tail`, greppable, and appendable
//! without rewriting the file. It is a local record, not an authority: the chain is the authority.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::address::PayoutAddress;
use crate::money::MicroUsd;
use crate::policy::Rail;
use crate::{Error, Result};

/// Seconds in a UTC day. Spent totals reset at midnight UTC, not at a local midnight.
const DAY: u64 = 86_400;

/// How a payment stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryState {
    /// Written before signing. The signature may or may not exist yet.
    Pending,
    /// The authorization (or transaction) is signed and may be submitted by anyone holding it.
    Signed,
    /// Confirmed on chain.
    Settled,
    /// Known not to have happened: refused, reverted, or expired unused.
    Failed,
    /// Signed but never submitted, and now past its validity window.
    Abandoned,
}

impl EntryState {
    /// Whether this state counts against a spending cap.
    ///
    /// `Pending` counts: the signature may exist a moment later, and a cap that ignores the
    /// in-flight payment is a cap that can be exceeded by paying twice quickly.
    pub fn counts_as_spend(self) -> bool {
        matches!(
            self,
            EntryState::Pending | EntryState::Signed | EntryState::Settled
        )
    }

    /// Stable lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            EntryState::Pending => "pending",
            EntryState::Signed => "signed",
            EntryState::Settled => "settled",
            EntryState::Failed => "failed",
            EntryState::Abandoned => "abandoned",
        }
    }
}

/// One line of the ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Which rail the payment uses.
    pub rail: Rail,
    /// CAIP-2 network, e.g. `eip155:8453`.
    pub network: String,
    /// Asset ticker, e.g. `usdcbase`.
    pub asset: String,
    /// Payer address.
    pub from: String,
    /// Payee address.
    pub to: String,
    /// EIP-3009 nonce (rail A) or transaction nonce (rail B).
    pub nonce: String,
    /// Amount in USD.
    pub amount: MicroUsd,
    /// Unix seconds when the record was written.
    pub at: u64,
    /// Current state.
    pub state: EntryState,
    /// Free text: a signature digest, an error, a transaction hash.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Entry {
    /// The uniqueness key: one signature per `(rail, payer, nonce)`.
    pub fn key(&self) -> (Rail, String, String) {
        (self.rail, self.from.clone(), self.nonce.clone())
    }
}

/// The ledger file plus the index needed to enforce uniqueness.
#[derive(Debug)]
pub struct Ledger {
    path: PathBuf,
    entries: Vec<Entry>,
    keys: HashSet<(Rail, String, String)>,
}

impl Ledger {
    /// Open a ledger, creating it if it does not exist, and load every record.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut entries = Vec::new();

        match File::open(&path) {
            Ok(file) => {
                for (index, line) in BufReader::new(file).lines().enumerate() {
                    let line = line.map_err(|error| {
                        Error::Invalid(format!("ledger {}: {error}", path.display()))
                    })?;
                    if line.trim().is_empty() {
                        continue;
                    }
                    let entry: Entry = serde_json::from_str(&line).map_err(|error| {
                        Error::Invalid(format!(
                            "ledger {} line {}: {error}",
                            path.display(),
                            index + 1
                        ))
                    })?;
                    entries.push(entry);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(Error::Invalid(format!(
                    "could not read ledger {}: {error}",
                    path.display()
                )))
            }
        }

        let mut keys = HashSet::with_capacity(entries.len());
        for entry in &entries {
            keys.insert(entry.key());
        }

        Ok(Self {
            path,
            entries,
            keys,
        })
    }

    /// Where the ledger lives.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every record, oldest first.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Append a new payment, refusing a duplicate `(rail, from, nonce)`.
    pub fn append(&mut self, entry: Entry) -> Result<()> {
        if self.keys.contains(&entry.key()) {
            return Err(Error::Invalid(format!(
                "{} nonce {} from {} is already in the ledger: refusing to reuse it",
                entry.rail.as_str(),
                entry.nonce,
                entry.from
            )));
        }
        self.write(entry)?;
        self.keys
            .insert(self.entries.last().expect("write appends one entry").key());
        Ok(())
    }

    /// Write one record and keep it in memory. No uniqueness guard: callers decide.
    fn write(&mut self, entry: Entry) -> Result<()> {
        let mut line = serde_json::to_vec(&entry)?;
        line.push(b'\n');

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|error| {
                Error::Invalid(format!(
                    "could not open ledger {} for append: {error}",
                    self.path.display()
                ))
            })?;
        // One write call per record, and the record is on disk before the caller signs anything.
        file.write_all(&line).map_err(|error| {
            Error::Invalid(format!(
                "could not append to ledger {}: {error}",
                self.path.display()
            ))
        })?;
        file.sync_data().map_err(|error| {
            Error::Invalid(format!(
                "could not flush ledger {}: {error}",
                self.path.display()
            ))
        })?;

        self.entries.push(entry);
        Ok(())
    }

    /// Append a state change for an existing `(rail, from, nonce)`, keeping the original record.
    ///
    /// The key is reused on purpose: this is the same payment, one line further on. The original
    /// record stays exactly as it was written.
    pub fn resolve(
        &mut self,
        rail: Rail,
        from: &str,
        nonce: &str,
        state: EntryState,
        detail: Option<String>,
    ) -> Result<()> {
        let key = (rail, from.to_string(), nonce.to_string());
        let original = self
            .entries
            .iter()
            .rev()
            .find(|entry| entry.key() == key)
            .cloned()
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "no ledger record for {} nonce {nonce}: resolve needs an existing payment",
                    rail.as_str()
                ))
            })?;

        let change = Entry {
            state,
            at: now(),
            detail,
            ..original
        };
        self.write(change)
    }

    /// Whether this `(rail, from, nonce)` has ever been recorded.
    pub fn contains(&self, rail: Rail, from: &str, nonce: &str) -> bool {
        self.keys
            .contains(&(rail, from.to_string(), nonce.to_string()))
    }

    /// Today's spend across all payees, counting in-flight payments.
    pub fn spent_today(&self, now: u64) -> MicroUsd {
        let day = now / DAY;
        self.entries
            .iter()
            .filter(|entry| entry.at / DAY == day && entry.state.counts_as_spend())
            .map(|entry| entry.amount)
            .fold(MicroUsd::ZERO, |total, amount| {
                total
                    .checked_add(amount)
                    .unwrap_or(MicroUsd::from_micros(u64::MAX))
            })
    }

    /// Today's spend to one payee, counting in-flight payments.
    pub fn spent_to_payee_today(&self, now: u64, payee: &PayoutAddress) -> MicroUsd {
        let day = now / DAY;
        self.entries
            .iter()
            .filter(|entry| entry.at / DAY == day && entry.state.counts_as_spend())
            .filter(|entry| {
                PayoutAddress::parse(&entry.to)
                    .map(|to| to.matches(payee.as_str()))
                    .unwrap_or(false)
            })
            .map(|entry| entry.amount)
            .fold(MicroUsd::ZERO, |total, amount| {
                total
                    .checked_add(amount)
                    .unwrap_or(MicroUsd::from_micros(u64::MAX))
            })
    }
}

/// Unix seconds now.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ledger(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("nowpay-ledger-{name}-{}.jsonl", now()));
        let _ = std::fs::remove_file(&path);
        path
    }

    fn payee() -> PayoutAddress {
        PayoutAddress::parse("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913").unwrap()
    }

    fn entry(nonce: &str, amount: &str, at: u64) -> Entry {
        Entry {
            rail: Rail::X402,
            network: "eip155:8453".to_string(),
            asset: "usdcbase".to_string(),
            from: "0x857b06519E91e3A54538791bDbb0E22373e36b66".to_string(),
            to: payee().as_str().to_string(),
            nonce: nonce.to_string(),
            amount: MicroUsd::parse(amount).unwrap(),
            at,
            state: EntryState::Pending,
            detail: None,
        }
    }

    #[test]
    fn a_nonce_cannot_be_spent_twice() {
        let path = temp_ledger("dup");
        let mut ledger = Ledger::open(&path).unwrap();
        ledger.append(entry("0x01", "0.05", 1_000)).unwrap();

        let error = ledger.append(entry("0x01", "0.05", 1_001)).unwrap_err();
        assert!(error.to_string().contains("refusing to reuse"), "{error}");

        // A different nonce, or a different payer, is a different payment.
        ledger.append(entry("0x02", "0.05", 1_002)).unwrap();
        let mut other_payer = entry("0x01", "0.05", 1_003);
        other_payer.from = "0x4200000000000000000000000000000000000006".to_string();
        ledger.append(other_payer).unwrap();

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_index_survives_a_restart() {
        let path = temp_ledger("restart");
        {
            let mut ledger = Ledger::open(&path).unwrap();
            ledger.append(entry("0xaa", "0.05", 1_000)).unwrap();
        }
        let ledger = Ledger::open(&path).unwrap();
        assert_eq!(ledger.entries().len(), 1);
        assert!(ledger.contains(
            Rail::X402,
            "0x857b06519E91e3A54538791bDbb0E22373e36b66",
            "0xaa"
        ));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn spent_today_counts_in_flight_and_ignores_other_days() {
        let path = temp_ledger("totals");
        let mut ledger = Ledger::open(&path).unwrap();
        let today = 20_000 * DAY + 5;
        ledger.append(entry("0x01", "0.05", today)).unwrap();
        ledger.append(entry("0x02", "0.25", today)).unwrap();
        // Yesterday's payment, even a settled one, does not count.
        let mut yesterday = entry("0x03", "1.00", today - DAY);
        yesterday.state = EntryState::Settled;
        ledger.append(yesterday).unwrap();
        // A failed attempt does not count.
        let mut failed = entry("0x04", "2.00", today);
        failed.state = EntryState::Failed;
        ledger.append(failed).unwrap();

        assert_eq!(ledger.spent_today(today), MicroUsd::parse("0.30").unwrap());
        assert_eq!(
            ledger.spent_to_payee_today(today, &payee()),
            MicroUsd::parse("0.30").unwrap()
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_state_change_is_appended_not_rewritten() {
        let path = temp_ledger("resolve");
        let mut ledger = Ledger::open(&path).unwrap();
        ledger.append(entry("0xbb", "0.05", 1_000)).unwrap();
        ledger
            .resolve(
                Rail::X402,
                "0x857b06519E91e3A54538791bDbb0E22373e36b66",
                "0xbb",
                EntryState::Settled,
                Some("0xdeadbeef".to_string()),
            )
            .unwrap();

        let lines = std::fs::read_to_string(&path).unwrap();
        assert_eq!(lines.lines().count(), 2, "the original record is kept");
        assert!(lines.lines().nth(1).unwrap().contains("\"settled\""));

        // Resolving an unknown nonce is an error, not a new payment.
        assert!(ledger
            .resolve(
                Rail::X402,
                "0x857b06519E91e3A54538791bDbb0E22373e36b66",
                "0xcc",
                EntryState::Settled,
                None
            )
            .is_err());

        let _ = std::fs::remove_file(&path);
    }
}
