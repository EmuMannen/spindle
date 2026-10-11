// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

fn main() {
    let db_path = std::env::args().nth(1).unwrap();
    let conn = rusqlite::Connection::open(&db_path).unwrap();

    println!("=== ALBUMS ===");
    let mut stmt = conn.prepare("SELECT id, title, album_artist, genre, year, directory_path, art_source, art_path, art_mime FROM albums").unwrap();
    let rows = stmt.query_map([], |r| {
        Ok(format!(
            "id={} title={:?} artist={:?} genre={:?} year={:?}\n  dir={:?}\n  art_source={:?} art_path={:?} art_mime={:?}",
            r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?, r.get::<_, Option<i64>>(4)?,
            r.get::<_, String>(5)?, r.get::<_, String>(6)?,
            r.get::<_, Option<String>>(7)?, r.get::<_, Option<String>>(8)?,
        ))
    }).unwrap();
    for r in rows { println!("{}\n", r.unwrap()); }

    println!("=== TRACKS ===");
    let mut stmt = conn.prepare("SELECT album_id, disc_no, track_no, title, artist, duration_ms, sample_rate, bits_per_sample, channels, replaygain_track_gain_db, replaygain_album_gain_db FROM tracks ORDER BY album_id, disc_no, track_no").unwrap();
    let rows = stmt.query_map([], |r| {
        Ok(format!(
            "album={} d{}t{:02} {:?} artist={:?} dur={}ms {}Hz/{}bit/{}ch rg_track={:?} rg_album={:?}",
            r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?,
            r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?,
            r.get::<_, i64>(5)?, r.get::<_, i64>(6)?, r.get::<_, i64>(7)?, r.get::<_, i64>(8)?,
            r.get::<_, Option<f64>>(9)?, r.get::<_, Option<f64>>(10)?,
        ))
    }).unwrap();
    for r in rows { println!("{}", r.unwrap()); }
}
