use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use flate2::read::GzDecoder;

#[derive(Debug, Clone, Default)]
pub struct LevelDatSummary {
    pub level_name: Option<String>,
    pub game_type: Option<i32>,
    pub last_played_ms: Option<i64>,
}

impl LevelDatSummary {
    pub fn game_mode_label(&self) -> &'static str {
        match self.game_type {
            Some(0) => "Survival",
            Some(1) => "Creative",
            Some(2) => "Adventure",
            Some(3) => "Spectator",
            _ => "Survival",
        }
    }
}

/// Reads gzipped Minecraft 1.7.10 `level.dat` NBT without pulling heavy external NBT crates.
pub fn read_level_dat(path: &Path) -> Option<LevelDatSummary> {
    let file = File::open(path).ok()?;
    let mut decoder = GzDecoder::new(file);
    let mut buf = Vec::new();
    if decoder.read_to_end(&mut buf).is_err() {
        // Fallback: uncompressed NBT in unit tests
        buf = fs::read(path).ok()?;
    }

    let mut summary = LevelDatSummary::default();
    let mut cur = 0usize;
    if buf.first().copied()? != 10 {
        return None;
    }
    cur += 1;
    let _root_name = read_nbt_string(&buf, &mut cur)?;
    walk_compound(&buf, &mut cur, &mut summary)?;
    Some(summary)
}

fn walk_compound(buf: &[u8], cur: &mut usize, summary: &mut LevelDatSummary) -> Option<()> {
    loop {
        let tag = *buf.get(*cur)?;
        *cur += 1;
        if tag == 0 {
            break;
        }
        let name = read_nbt_string(buf, cur)?;
        match tag {
            3 => {
                let v = read_i32(buf, cur)?;
                if name == "GameType" {
                    summary.game_type = Some(v);
                }
            }
            4 => {
                let v = read_i64(buf, cur)?;
                if name == "LastPlayed" {
                    summary.last_played_ms = Some(v);
                }
            }
            8 => {
                let s = read_nbt_string(buf, cur)?;
                if name == "LevelName" {
                    summary.level_name = Some(s);
                }
            }
            10 => {
                walk_compound(buf, cur, summary)?;
            }
            other => skip_payload(buf, cur, other)?,
        }
    }
    Some(())
}

fn skip_payload(buf: &[u8], cur: &mut usize, tag: u8) -> Option<()> {
    match tag {
        1 => *cur += 1,
        2 => *cur += 2,
        3 | 5 => *cur += 4,
        4 | 6 => *cur += 8,
        7 => {
            let len = read_i32(buf, cur)?.max(0) as usize;
            *cur += len;
        }
        8 => {
            let _ = read_nbt_string(buf, cur)?;
        }
        9 => {
            let elem_tag = *buf.get(*cur)?;
            *cur += 1;
            let len = read_i32(buf, cur)?.max(0) as usize;
            for _ in 0..len {
                skip_payload(buf, cur, elem_tag)?;
            }
        }
        10 => {
            let mut dummy = LevelDatSummary::default();
            walk_compound(buf, cur, &mut dummy)?;
        }
        11 => {
            let len = read_i32(buf, cur)?.max(0) as usize;
            *cur += len * 4;
        }
        12 => {
            let len = read_i32(buf, cur)?.max(0) as usize;
            *cur += len * 8;
        }
        _ => return None,
    }
    if *cur <= buf.len() { Some(()) } else { None }
}

fn read_nbt_string(buf: &[u8], cur: &mut usize) -> Option<String> {
    let len = u16::from_be_bytes([*buf.get(*cur)?, *buf.get(*cur + 1)?]) as usize;
    *cur += 2;
    let slice = buf.get(*cur..*cur + len)?;
    *cur += len;
    Some(String::from_utf8_lossy(slice).into_owned())
}

fn read_i32(buf: &[u8], cur: &mut usize) -> Option<i32> {
    let bytes = [
        *buf.get(*cur)?,
        *buf.get(*cur + 1)?,
        *buf.get(*cur + 2)?,
        *buf.get(*cur + 3)?,
    ];
    *cur += 4;
    Some(i32::from_be_bytes(bytes))
}

fn read_i64(buf: &[u8], cur: &mut usize) -> Option<i64> {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(buf.get(*cur..*cur + 8)?);
    *cur += 8;
    Some(i64::from_be_bytes(bytes))
}
