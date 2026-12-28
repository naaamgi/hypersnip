//! A record is one atomic, user-protected file. The first format is independent of
//! the add-on version and of the user's export format. Only worker threads call this module.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use serde::{Deserialize, Serialize};

use crate::annot::model::Doc;
use crate::rect::Rect;
use crate::shot::finish::Source;
use crate::snip::frame::Frame;
use crate::snip::tone::Linear;

static WRITER: Mutex<()> = Mutex::new(());
const MAGIC: &[u8; 8] = b"HSNAP\0\0\x01";
const MAX_DOC: usize = 64 << 20;
const MAX_FILE: u64 = 512 << 20;

/// Monitor pixels follow the JSON header in order, as BGRA8, then optional scRGB16.
#[derive(Serialize, Deserialize)]
struct Header {
    doc: Doc,
    displays: Vec<(Rect, Option<f32>)>,
}

pub struct Record {
    pub doc: Doc,
    pub sources: Vec<Source>,
}

fn folder() -> Result<PathBuf> {
    let root = std::env::var_os("HYPERSNIP_CONFIG_DIR").filter(|s| !s.is_empty()).map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()).map(|p| PathBuf::from(p).join("HyperSnipHistory")))
        .context("no local profile for history")?;
    Ok(root.join("history-v1"))
}

// Full monitors can contain information outside the crop, including what a mosaic covers.
// Use the signed-in Windows user's DPAPI protection. Never fall back to clear text.
fn protect(data: &[u8], seal: bool) -> Result<Vec<u8>> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    let input = CRYPT_INTEGER_BLOB { cbData: data.len().try_into()?, pbData: data.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: DPAPI only reads the input for this call. The result belongs to
    // LocalFree and is copied before release. No UI on the background thread.
    unsafe {
        if seal {
            CryptProtectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)?;
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)?;
        }
        ensure!(!out.pbData.is_null(), "empty history data");
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(bytes)
    }
}

fn encode(doc: Doc, sources: &[Source]) -> Result<Vec<u8>> {
    ensure!(doc.valid_history(), "inconsistent history document");
    let displays = sources.iter().map(|s| (s.rect, s.light.as_ref().map(|h| h.white))).collect();
    let header = serde_json::to_vec(&Header { doc, displays })?;
    ensure!(header.len() <= MAX_DOC, "too much annotation data");
    let mut stream = ZlibEncoder::new(Vec::new(), Compression::fast());
    stream.write_all(MAGIC)?;
    stream.write_all(&(header.len() as u32).to_le_bytes())?;
    stream.write_all(&header)?;
    for s in sources {
        let bytes = s.image.as_bytes(0).context("missing capture")?;
        let size = s.width as usize * s.height as usize * 4;
        ensure!(bytes.len() == size && (s.width as i32, s.height as i32) == (s.rect.width(), s.rect.height()));
        stream.write_all(bytes)?;
        if let Some(light) = &s.light {
            ensure!(light.rgba.len() == size && light.width == s.width && light.height == s.height);
            stream.write_all(bytemuck::cast_slice(&light.rgba))?;
        }
    }
    let sealed = protect(&stream.finish()?, true)?;
    ensure!(sealed.len() as u64 <= MAX_FILE, "history data too large");
    Ok(sealed)
}

fn decode(bytes: &[u8], layout: &[Rect]) -> Result<Record> {
    let data = protect(bytes, false)?;
    let mut stream = ZlibDecoder::new(data.as_slice());
    let mut magic = [0; 8];
    stream.read_exact(&mut magic)?;
    ensure!(&magic == MAGIC, "unsupported history format");
    let mut len = [0; 4];
    stream.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    ensure!(len <= MAX_DOC);
    let mut json = vec![0; len];
    stream.read_exact(&mut json)?;
    let Header { doc, displays } = serde_json::from_slice(&json)?;
    let bounds = layout.iter().fold(Rect::default(), |b, r| b.union(r));
    ensure!(doc.limit == bounds && doc.valid_history());
    ensure!(displays.len() == layout.len() && !layout.is_empty());
    // Match by virtual coordinates: on restart Windows can enumerate the same
    // monitors in another order. Never fill a gap with today's desktop pixels.
    let mut sources = vec![None; layout.len()];
    for (rect, white) in displays {
        let i = layout.iter().position(|r| *r == rect).context("monitor layout changed")?;
        ensure!(sources[i].is_none() && !rect.is_empty());
        let (width, height) = (rect.width() as u32, rect.height() as u32);
        let size = width as usize * height as usize * 4;
        let mut bgra = vec![0; size];
        stream.read_exact(&mut bgra)?;
        let mut s = Source::from_frame(rect, Frame { width, height, bgra }).context("invalid screen")?;
        if let Some(white) = white {
            ensure!(white > 0. && white.is_finite());
            let mut rgba = vec![0u16; size];
            stream.read_exact(bytemuck::cast_slice_mut(&mut rgba))?;
            s.light = Some(Arc::new(Linear { width, height, white, rgba }));
        }
        sources[i] = Some(s);
    }
    ensure!(stream.read(&mut [0])? == 0);
    Ok(Record { doc, sources: sources.into_iter().flatten().collect() })
}

fn ids(dir: &Path) -> Result<Vec<u64>> {
    let entries = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut ids = vec![];
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".hsnap"))
            && let Ok(n) = stem.parse::<u64>()
            && n.to_string() == stem && entry.file_type()?.is_file()
        {
            ids.push(n);
        }
    }
    ids.sort_unstable_by(|a, b| b.cmp(a));
    Ok(ids)
}

fn prune(dir: &Path, limit: usize) -> Result<()> {
    if limit != 0 {
        for id in ids(dir)?.into_iter().skip(limit) {
            fs::remove_file(dir.join(format!("{id}.hsnap")))?;
        }
    }
    Ok(())
}

/// Called on the settings writer after a successful Apply. Zero suspends recording.
pub fn set_limit(limit: usize) {
    let _lock = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = folder().and_then(|dir| prune(&dir, limit)) {
        log::warn!("history: could not trim old records: {e}");
    }
}

fn commit(dir: &Path, data: &[u8], limit: usize) -> Result<()> {
    ensure!(limit > 0);
    fs::create_dir_all(dir)?;
    let clock = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros())?;
    let newest = ids(dir)?.first().copied().unwrap_or(0);
    let id = clock.max(newest.checked_add(1).context("invalid history id")?);
    let tmp = dir.join(format!(".{id}-{}.writing", std::process::id()));
    let mut file = File::create_new(&tmp)?;
    let write = (|| -> std::io::Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, dir.join(format!("{id}.hsnap")))
    })();
    if let Err(e) = write {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    prune(dir, limit)
}

pub fn save(doc: Doc, sources: &[Source], limit: usize) -> Result<()> {
    let _lock = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let dir = folder()?;
    let data = encode(doc, sources)?;
    commit(&dir, &data, limit)
}

pub fn recent() -> Result<Vec<u64>> {
    ids(&folder()?)
}

pub fn open(id: u64, layout: &[Rect]) -> Result<Record> {
    open_in(&folder()?, id, layout)
}

fn open_in(dir: &Path, id: u64, layout: &[Rect]) -> Result<Record> {
    let file = File::open(dir.join(format!("{id}.hsnap")))?;
    ensure!(file.metadata()?.len() <= MAX_FILE);
    let mut data = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= MAX_FILE);
    decode(&data, layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annot::model::STANDARD;

    #[test]
    fn reopen_edit_and_save_an_independent_revision_on_disk() {
        use crate::annot::model::{FRect, Kind, Tool};
        let dir = std::env::temp_dir().join(format!("hs-replay-{}-{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        let desktop = Rect::new(0, 0, 128, 96);
        let crop = Rect::new(16, 20, 110, 76);
        let mut frame = Frame::filled(128, 96, [0, 0, 0, 255]);
        frame.bgra[..4].copy_from_slice(&[32, 48, 64, 255]); // outside the crop
        let source = Source::from_frame(desktop, frame).unwrap();
        let mut doc = Doc::new(crop, desktop, 1., STANDARD[0]);
        doc.tool = Tool::Arrow;
        let arrow = doc.new_item(Kind::Arrow { a: (30., 30.), b: (56., 55.) });
        let id = doc.add(arrow);
        doc.tool = Tool::Text;
        let label = doc.begin_text((60., 30.));
        doc.type_text("설명 1");
        commit(&dir, &encode(doc.for_history(), &[source]).unwrap(), 2).unwrap();

        let first = ids(&dir).unwrap()[0];
        let Record { mut doc, sources } = open_in(&dir, first, &[desktop]).unwrap();
        assert_eq!(doc.sel, crop);
        assert!(doc.undo() && doc.item(label).is_none());
        assert!(doc.redo());
        doc.push_undo();
        let moved = doc.item(id).unwrap().moved((4., 8.));
        doc.replace_item(id, moved.clone());
        doc.edit_text(label);
        assert!(doc.backspace() && doc.type_text("2, 수정."));
        doc.finish_edit();
        doc.push_undo();
        doc.set_sel(FRect::of(desktop));
        commit(&dir, &encode(doc.for_history(), &sources).unwrap(), 2).unwrap();

        let revisions = ids(&dir).unwrap();
        assert_eq!(revisions[1], first);
        let mut updated = open_in(&dir, revisions[0], &[desktop]).unwrap();
        assert_eq!(updated.doc.sel, desktop);
        assert_eq!(&updated.sources[0].image.as_bytes(0).unwrap()[..4], &[32, 48, 64, 255]);
        assert_eq!(updated.doc.item(id), Some(&moved));
        assert!(matches!(&updated.doc.item(label).unwrap().kind, Kind::Text { text, .. } if text == "설명 2, 수정."));
        assert!(updated.doc.undo() && updated.doc.sel == crop);
        assert_ne!(open_in(&dir, first, &[desktop]).unwrap().doc.item(id), Some(&moved));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reopening_keeps_full_monitors_and_original_hdr_pixels() {
        let left = Rect::new(-16, 0, 0, 10);
        let right = Rect::new(0, 0, 32, 24);
        let doc = Doc::new(Rect::new(4, 4, 14, 12), left.union(&right), 1., STANDARD[0]);
        let a = Source::from_frame(left, Frame::filled(16, 10, [17, 3, 4, 255])).unwrap();
        let mut b = Source::from_frame(right, Frame::filled(32, 24, [7, 9, 10, 255])).unwrap();
        b.light = Some(Arc::new(Linear { width: 32, height: 24, white: 2., rgba: vec![13; 32*24*4] }));
        let mut sealed = encode(doc.for_history(), &[a.clone(), b.clone()]).unwrap();
        let r = decode(&sealed, &[right, left]).unwrap();
        assert_eq!(r.doc.sel, doc.sel);
        assert_eq!(r.sources[0].light, b.light);
        assert_eq!(r.sources[1].image.as_bytes(0), a.image.as_bytes(0));
        assert!(decode(&sealed, &[right]).is_err());
        sealed.truncate(sealed.len()/2);
        assert!(decode(&sealed, &[left, right]).is_err());
    }

    #[test]
    fn retention_never_touches_exports_or_unknown_files() {
        let dir = std::env::temp_dir().join(format!("hs-retention-{}-{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&dir).unwrap();
        let other = ["photo.png", "other.hsnap", "12.jpg", ".partial.writing"];
        for f in other { fs::write(dir.join(f), b"leave alone").unwrap(); }
        for i in 1..=4 { commit(&dir, &[i], 3).unwrap(); }
        let list = ids(&dir).unwrap();
        assert_eq!(list.len(), 3);
        prune(&dir, 0).unwrap();
        assert_eq!(list, ids(&dir).unwrap());
        prune(&dir, 1).unwrap();
        assert_eq!(ids(&dir).unwrap(), [list[0]]);
        assert_eq!(fs::read(dir.join(format!("{}.hsnap", list[0]))).unwrap(), [4]);
        for f in other { assert_eq!(fs::read(dir.join(f)).unwrap(), b"leave alone"); }
        fs::remove_dir_all(dir).unwrap();
    }
}
