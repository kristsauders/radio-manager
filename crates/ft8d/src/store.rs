//! SQLite persistence: cycles, decodes, seen stations, band scores, events.

use std::path::PathBuf;

use ft8_core::{Band, BandScore, Decode, first_call, is_interesting};
use rusqlite::{params, Connection};

pub struct Store {
    con: Connection,
}

impl Store {
    pub fn open(path: &PathBuf) -> Result<Self, rusqlite::Error> {
        let con = Connection::open(path)?;
        con.execute_batch(
            "CREATE TABLE IF NOT EXISTS cycles(
                id INTEGER PRIMARY KEY, utc_start TEXT, band TEXT, freq INTEGER,
                n_decodes INTEGER, unique_calls INTEGER, mean_snr REAL,
                max_snr INTEGER, n_cq INTEGER, decode_secs REAL);
             CREATE TABLE IF NOT EXISTS decodes(
                id INTEGER PRIMARY KEY, cycle_id INTEGER, utc_start TEXT, band TEXT,
                freq INTEGER, snr INTEGER, offset INTEGER, raw TEXT);
             CREATE TABLE IF NOT EXISTS seen(
                call TEXT PRIMARY KEY, first_seen TEXT, last_seen TEXT, count INTEGER,
                first_band TEXT, last_band TEXT);
             CREATE TABLE IF NOT EXISTS band_state(
                band TEXT PRIMARY KEY, ewma REAL, last_seen REAL, visits INTEGER);
             CREATE TABLE IF NOT EXISTS events(
                id INTEGER PRIMARY KEY, utc TEXT, kind TEXT, band TEXT, freq INTEGER,
                call TEXT, detail TEXT);",
        )?;
        Ok(Self { con })
    }

    pub fn band_score(&self, band: &str) -> Option<BandScore> {
        self.con
            .query_row(
                "SELECT ewma, last_seen, visits FROM band_state WHERE band = ?1",
                params![band],
                |r| {
                    Ok(BandScore {
                        ewma: r.get(0)?,
                        last_seen_epoch: r.get(1)?,
                        visits: r.get(2)?,
                    })
                },
            )
            .ok()
    }

    pub fn store_cycle(&mut self, band: &Band, cycle_start_epoch: f64, rows: &[Decode]) {
        let utc = format_epoch_utc(cycle_start_epoch);
        let unique: std::collections::HashSet<String> =
            rows.iter().filter_map(|r| first_call(&r.raw)).collect();
        let mean_snr = if rows.is_empty() {
            None
        } else {
            Some(rows.iter().map(|r| r.snr as f64).sum::<f64>() / rows.len() as f64)
        };
        let max_snr = rows.iter().map(|r| r.snr).max();
        let n_cq = rows.iter().filter(|r| r.raw.starts_with("CQ ")).count() as i64;

        let prev = self.band_score(band.label).unwrap_or_default();
        let updated = prev.update(rows.len(), cycle_start_epoch);
        let mut tx = self.con.transaction().ok();
        if let Some(tx) = tx.as_mut() {
            let cid = tx
                .execute(
                    "INSERT INTO cycles(utc_start,band,freq,n_decodes,unique_calls,mean_snr,max_snr,n_cq,decode_secs)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,NULL)",
                    params![utc, band.label, band.freq_hz, rows.len() as i64, unique.len() as i64, mean_snr, max_snr, n_cq],
                )
                .ok()
                .map(|_| tx.last_insert_rowid())
                .unwrap_or_default();

            for r in rows {
                tx.execute(
                    "INSERT INTO decodes(cycle_id,utc_start,band,freq,snr,offset,raw) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                    params![cid, utc, band.label, band.freq_hz, r.snr, r.offset, r.raw],
                )
                .ok();
                if let Some(call) = first_call(&r.raw) {
                    let first_seen: Option<String> = tx
                        .query_row("SELECT first_seen FROM seen WHERE call = ?1", params![call], |r| r.get(0))
                        .ok();
                    if first_seen.is_none() {
                        tx.execute(
                            "INSERT INTO seen(call,first_seen,last_seen,count,first_band,last_band) VALUES(?1,?2,?2,1,?3,?3)",
                            params![call, utc, band.label],
                        )
                        .ok();
                        tx.execute(
                            "INSERT INTO events(utc,kind,band,freq,call,detail) VALUES(?1,'first_seen',?2,?3,?4,?5)",
                            params![utc, band.label, band.freq_hz, call, if is_interesting(&call) { "interesting" } else { "" }],
                        )
                        .ok();
                    } else {
                        tx.execute(
                            "UPDATE seen SET last_seen=?1, count=count+1, last_band=?2 WHERE call=?3",
                            params![utc, band.label, call],
                        )
                        .ok();
                    }
                    if r.raw.starts_with("CQ ") && is_interesting(&call) {
                        tx.execute(
                            "INSERT INTO events(utc,kind,band,freq,call,detail) VALUES(?1,'cq_interesting',?2,?3,?4,?5)",
                            params![utc, band.label, band.freq_hz, call, r.raw],
                        )
                        .ok();
                    }
                }
            }
            tx.execute(
                "INSERT OR REPLACE INTO band_state(band,ewma,last_seen,visits) VALUES(?1,?2,?3,?4)",
                params![band.label, updated.ewma, updated.last_seen_epoch, updated.visits],
            )
            .ok();
            if rows.len() >= 25 {
                tx.execute(
                    "INSERT INTO events(utc,kind,band,freq,detail) VALUES(?1,'hot_band',?2,?3,?4)",
                    params![utc, band.label, band.freq_hz, format!("{} decodes", rows.len())],
                )
                .ok();
            }
        }
        if let Some(tx) = tx.take() {
            tx.commit().ok();
        }
    }
}

fn format_epoch_utc(epoch: f64) -> String {
    let (y, mo, d, h, mi, s) = super::civil_from_epoch(epoch as i64);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}
