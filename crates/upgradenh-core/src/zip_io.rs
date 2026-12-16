use crate::plan::CancelToken;
use anyhow::{Context, Result, bail};
use crc32fast::Hasher as Crc32Hasher;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct ZipEntryMeta {
    pub name: String,
    pub is_dir: bool,
    pub compression_method: u16,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub local_header_offset: u64,
}

/// Pure-Rust ZIP32 reader built directly on `flate2` + `crc32fast`, sharing identical
/// Central Directory parsing logic between local `.zip` files and HTTP `Range` requests.
pub struct SimpleZipReader {
    file: File,
    file_len: u64,
    pub entries: Vec<ZipEntryMeta>,
}

impl SimpleZipReader {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)
            .with_context(|| format!("Failed to open ZIP archive {}", path.display()))?;
        let file_len = file.metadata()?.len();
        let tail_len = file_len.min(131_072) as usize;
        file.seek(SeekFrom::End(-(tail_len as i64)))?;
        let mut tail = vec![0u8; tail_len];
        file.read_exact(&mut tail)?;

        let (cd_offset, cd_size) = parse_eocd_from_tail(&tail)
            .with_context(|| format!("Invalid ZIP EOCD in {}", path.display()))?;
        if cd_offset + cd_size > file_len {
            bail!("Corrupt ZIP Central Directory bounds in {}", path.display());
        }

        file.seek(SeekFrom::Start(cd_offset))?;
        let mut cd_buf = vec![0u8; cd_size as usize];
        file.read_exact(&mut cd_buf)?;
        let entries = parse_central_directory(&cd_buf);

        Ok(Self {
            file,
            file_len,
            entries,
        })
    }

    pub fn read_entry_bytes(&mut self, meta: &ZipEntryMeta) -> Result<Vec<u8>> {
        let max_read = (self.file_len.saturating_sub(meta.local_header_offset))
            .min(meta.compressed_size + 512) as usize;
        self.file.seek(SeekFrom::Start(meta.local_header_offset))?;
        let mut buf = vec![0u8; max_read];
        self.file.read_exact(&mut buf)?;
        decode_local_zip_entry(&buf, meta.compression_method, meta.compressed_size as usize)
            .with_context(|| format!("Failed to decode ZIP entry `{}`", meta.name))
    }
}

/// Minimal pure-Rust ZIP32 writer (`flate2` deflate) used for packaging test & local archives.
pub struct SimpleZipWriter<W: Write + Seek> {
    writer: W,
    central_dir: Vec<WrittenEntry>,
}

struct WrittenEntry {
    name: String,
    crc32: u32,
    comp_size: u32,
    uncomp_size: u32,
    offset: u32,
}

impl<W: Write + Seek> SimpleZipWriter<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            central_dir: Vec::new(),
        }
    }

    pub fn add_file(&mut self, name: &str, data: &[u8]) -> Result<()> {
        let offset = self.writer.stream_position()? as u32;
        let mut crc = Crc32Hasher::new();
        crc.update(data);
        let crc32 = crc.finalize();

        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data)?;
        let compressed = encoder.finish()?;

        let name_bytes = name.as_bytes();
        // Local file header (0x04034b50)
        self.writer.write_all(&[0x50, 0x4b, 0x03, 0x04])?;
        self.writer.write_all(&20u16.to_le_bytes())?; // version needed
        self.writer.write_all(&0u16.to_le_bytes())?; // flags
        self.writer.write_all(&8u16.to_le_bytes())?; // method = deflate
        self.writer.write_all(&0u16.to_le_bytes())?; // mod time
        self.writer.write_all(&0u16.to_le_bytes())?; // mod date
        self.writer.write_all(&crc32.to_le_bytes())?;
        self.writer
            .write_all(&(compressed.len() as u32).to_le_bytes())?;
        self.writer.write_all(&(data.len() as u32).to_le_bytes())?;
        self.writer
            .write_all(&(name_bytes.len() as u16).to_le_bytes())?;
        self.writer.write_all(&0u16.to_le_bytes())?; // extra len
        self.writer.write_all(name_bytes)?;
        self.writer.write_all(&compressed)?;

        self.central_dir.push(WrittenEntry {
            name: name.to_string(),
            crc32,
            comp_size: compressed.len() as u32,
            uncomp_size: data.len() as u32,
            offset,
        });
        Ok(())
    }

    pub fn finish(mut self) -> Result<W> {
        let cd_offset = self.writer.stream_position()? as u32;
        for e in &self.central_dir {
            let name_bytes = e.name.as_bytes();
            self.writer.write_all(&[0x50, 0x4b, 0x01, 0x02])?;
            self.writer.write_all(&20u16.to_le_bytes())?; // version made by
            self.writer.write_all(&20u16.to_le_bytes())?; // version needed
            self.writer.write_all(&0u16.to_le_bytes())?; // flags
            self.writer.write_all(&8u16.to_le_bytes())?; // deflate
            self.writer.write_all(&0u16.to_le_bytes())?; // time
            self.writer.write_all(&0u16.to_le_bytes())?; // date
            self.writer.write_all(&e.crc32.to_le_bytes())?;
            self.writer.write_all(&e.comp_size.to_le_bytes())?;
            self.writer.write_all(&e.uncomp_size.to_le_bytes())?;
            self.writer
                .write_all(&(name_bytes.len() as u16).to_le_bytes())?;
            self.writer.write_all(&0u16.to_le_bytes())?; // extra
            self.writer.write_all(&0u16.to_le_bytes())?; // comment
            self.writer.write_all(&0u16.to_le_bytes())?; // disk
            self.writer.write_all(&0u16.to_le_bytes())?; // internal attrs
            self.writer.write_all(&0u32.to_le_bytes())?; // external attrs
            self.writer.write_all(&e.offset.to_le_bytes())?;
            self.writer.write_all(name_bytes)?;
        }
        let cd_end = self.writer.stream_position()? as u32;
        let cd_size = cd_end - cd_offset;
        let count = self.central_dir.len() as u16;

        // EOCD (0x06054b50)
        self.writer.write_all(&[0x50, 0x4b, 0x05, 0x06])?;
        self.writer.write_all(&0u16.to_le_bytes())?;
        self.writer.write_all(&0u16.to_le_bytes())?;
        self.writer.write_all(&count.to_le_bytes())?;
        self.writer.write_all(&count.to_le_bytes())?;
        self.writer.write_all(&cd_size.to_le_bytes())?;
        self.writer.write_all(&cd_offset.to_le_bytes())?;
        self.writer.write_all(&0u16.to_le_bytes())?;
        self.writer.flush()?;
        Ok(self.writer)
    }
}

pub fn parse_eocd_from_tail(tail: &[u8]) -> Option<(u64, u64)> {
    if tail.len() < 22 {
        return None;
    }
    for i in (0..=tail.len() - 22).rev() {
        if tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] {
            let cd_size = u32::from_le_bytes(tail[i + 12..i + 16].try_into().ok()?) as u64;
            let cd_offset = u32::from_le_bytes(tail[i + 16..i + 20].try_into().ok()?) as u64;
            if cd_offset != 0xFFFF_FFFF && cd_size != 0xFFFF_FFFF {
                return Some((cd_offset, cd_size));
            }
        }
    }
    None
}

pub fn parse_central_directory(cd: &[u8]) -> Vec<ZipEntryMeta> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 46 <= cd.len() && cd[pos..pos + 4] == [0x50, 0x4b, 0x01, 0x02] {
        let method = u16::from_le_bytes([cd[pos + 10], cd[pos + 11]]);
        let comp_size =
            u32::from_le_bytes([cd[pos + 20], cd[pos + 21], cd[pos + 22], cd[pos + 23]]) as u64;
        let uncomp_size =
            u32::from_le_bytes([cd[pos + 24], cd[pos + 25], cd[pos + 26], cd[pos + 27]]) as u64;
        let name_len = u16::from_le_bytes([cd[pos + 28], cd[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([cd[pos + 30], cd[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([cd[pos + 32], cd[pos + 33]]) as usize;
        let local_off =
            u32::from_le_bytes([cd[pos + 42], cd[pos + 43], cd[pos + 44], cd[pos + 45]]) as u64;

        let name_end = pos + 46 + name_len;
        if name_end > cd.len() {
            break;
        }
        let name = String::from_utf8_lossy(&cd[pos + 46..name_end]).replace('\\', "/");
        let is_dir = name.ends_with('/');
        out.push(ZipEntryMeta {
            name,
            is_dir,
            compression_method: method,
            compressed_size: comp_size,
            uncompressed_size: uncomp_size,
            local_header_offset: local_off,
        });
        pos = name_end + extra_len + comment_len;
    }
    out
}

pub fn decode_local_zip_entry(slice: &[u8], method: u16, comp_size: usize) -> Option<Vec<u8>> {
    if slice.len() < 30 || slice[0..4] != [0x50, 0x4b, 0x03, 0x04] {
        return None;
    }
    let name_len = u16::from_le_bytes([slice[26], slice[27]]) as usize;
    let extra_len = u16::from_le_bytes([slice[28], slice[29]]) as usize;
    let data_start = 30 + name_len + extra_len;
    let payload = slice.get(data_start..data_start + comp_size)?;
    match method {
        0 => Some(payload.to_vec()),
        8 => {
            let mut decoder = DeflateDecoder::new(Cursor::new(payload));
            let mut out = Vec::new();
            decoder.read_to_end(&mut out).ok()?;
            Some(out)
        }
        _ => None,
    }
}

pub fn extract_zip_to_instance_dir(zip_path: &Path, dest_instance_dir: &Path) -> Result<()> {
    extract_zip_to_instance_dir_with_progress(
        zip_path,
        dest_instance_dir,
        &CancelToken::new(),
        |_, _| {},
    )
}

pub fn extract_zip_to_instance_dir_with_progress(
    zip_path: &Path,
    dest_instance_dir: &Path,
    cancel: &CancelToken,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<()> {
    fs::create_dir_all(dest_instance_dir)?;
    let mut reader = SimpleZipReader::open(zip_path)?;

    let mut common_top: Option<String> = None;
    let mut all_share_top = true;
    for entry in &reader.entries {
        let trimmed = entry.name.trim_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        if let Some((top, _)) = trimmed.split_once('/') {
            if top == "minecraft" || top == ".minecraft" || top == "patches" {
                all_share_top = false;
                break;
            }
            match &common_top {
                None => common_top = Some(top.to_string()),
                Some(existing) if existing != top => {
                    all_share_top = false;
                    break;
                }
                _ => {}
            }
        } else {
            all_share_top = false;
            break;
        }
    }

    let strip_prefix = if all_share_top { common_top } else { None };
    let metas = reader.entries.clone();
    let total_files = metas.iter().filter(|m| !m.is_dir).count().max(1) as u64;
    let mut unpacked_files = 0u64;
    on_progress(0, total_files);

    for meta in &metas {
        if cancel.is_cancelled() {
            bail!("Upgrade cancelled by user");
        }
        let rel = match &strip_prefix {
            Some(prefix) => meta
                .name
                .strip_prefix(&format!("{prefix}/"))
                .unwrap_or(&meta.name),
            None => &meta.name,
        };
        let rel = rel.trim_start_matches('/');
        if rel.is_empty() || rel.contains("..") {
            continue;
        }
        let out_path = dest_instance_dir.join(rel);
        if meta.is_dir {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(p) = out_path.parent() {
                fs::create_dir_all(p)?;
            }
            let bytes = reader.read_entry_bytes(meta)?;
            fs::write(&out_path, bytes)?;
            unpacked_files += 1;
            if unpacked_files.is_multiple_of(32) || unpacked_files == total_files {
                on_progress(unpacked_files, total_files);
            }
        }
    }
    Ok(())
}
