use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Maximum header prefix read when patching an existing `.m4a` file in place.
/// YouTube DASH `ftyp` + `moov` is typically ~700–1200 bytes; 16 KiB gives ample margin
/// while staying instantaneous (< 0.5 ms) on mobile flash storage.
const MAX_IN_PLACE_HEADER_SCAN_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy)]
struct BoxSpan {
    /// Start offset of this box (including its 8/16-byte header) relative to the root buffer.
    start: usize,
    /// Start offset of the box payload (immediately after the header).
    payload_start: usize,
    /// Exclusive end offset of this box relative to the root buffer.
    end: usize,
    /// FourCC box type (e.g. `b"moov"`, `b"mvhd"`).
    fourcc: [u8; 4],
}

fn read_u32_be(buf: &[u8], off: usize) -> Option<u32> {
    let slice = buf.get(off..off + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64_be(buf: &[u8], off: usize) -> Option<u64> {
    let slice = buf.get(off..off + 8)?;
    Some(u64::from_be_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn next_box(buf: &[u8], pos: usize, limit: usize) -> Option<BoxSpan> {
    if pos + 8 > limit || limit > buf.len() {
        return None;
    }
    let size32 = read_u32_be(buf, pos)? as usize;
    let fourcc = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];

    let (header_len, total_size) = if size32 == 1 {
        let size64 = read_u64_be(buf, pos + 8)?;
        let sz = usize::try_from(size64).ok()?;
        if sz < 16 {
            return None;
        }
        (16usize, sz)
    } else if size32 == 0 {
        (8usize, limit - pos)
    } else {
        if size32 < 8 {
            return None;
        }
        (8usize, size32)
    };

    let end = pos.checked_add(total_size)?;
    if end > limit {
        return None;
    }

    Some(BoxSpan {
        start: pos,
        payload_start: pos + header_len,
        end,
        fourcc,
    })
}

fn iter_child_boxes(buf: &[u8], start: usize, end: usize) -> Vec<BoxSpan> {
    let mut out = Vec::new();
    let mut pos = start;
    while let Some(span) = next_box(buf, pos, end) {
        out.push(span);
        if span.end <= pos {
            break;
        }
        pos = span.end;
    }
    out
}

/// Returns `true` if `stts` inside `trak -> mdia -> minf -> stbl` has `entry_count == 0`,
/// proving the `moov` box itself carries zero media samples (pure fragmented MP4).
fn trak_has_empty_stts(buf: &[u8], trak: BoxSpan) -> bool {
    for mdia in iter_child_boxes(buf, trak.payload_start, trak.end) {
        if &mdia.fourcc != b"mdia" {
            continue;
        }
        for minf in iter_child_boxes(buf, mdia.payload_start, mdia.end) {
            if &minf.fourcc != b"minf" {
                continue;
            }
            for stbl in iter_child_boxes(buf, minf.payload_start, minf.end) {
                if &stbl.fourcc != b"stbl" {
                    continue;
                }
                for leaf in iter_child_boxes(buf, stbl.payload_start, stbl.end) {
                    if &leaf.fourcc == b"stts" {
                        // FullBox: version(1) + flags(3) + entry_count(4)
                        if let Some(entry_count) = read_u32_be(buf, leaf.payload_start + 4) {
                            return entry_count == 0;
                        }
                    }
                }
            }
        }
    }
    false
}

/// Zeroes a FullBox's duration field in place (`v0`: 4 bytes, `v1`: 8 bytes) if non-zero.
/// Returns `true` if any byte was actually changed.
fn zero_fullbox_duration(
    buf: &mut [u8],
    span: BoxSpan,
    v0_payload_offset: usize,
    v1_payload_offset: usize,
) -> bool {
    let Some(&version) = buf.get(span.payload_start) else {
        return false;
    };
    let (dur_off, dur_len) = match version {
        0 => (span.payload_start + v0_payload_offset, 4usize),
        1 => (span.payload_start + v1_payload_offset, 8usize),
        _ => return false,
    };
    if dur_off + dur_len > span.end {
        return false;
    }
    let slice = &mut buf[dur_off..dur_off + dur_len];
    if slice.iter().all(|&b| b == 0) {
        return false;
    }
    slice.fill(0);
    true
}

/// Fixes YouTube DASH fragmented MP4 (`fMP4`) audio headers in place so Apple `AVPlayer`
/// and iOS Lock Screen (`MPNowPlayingInfoCenter`) report the true song duration instead of 2×.
///
/// YouTube DASH `.m4a` streams (`itag 139`, `itag 140`, etc.) violate ISO/IEC 14496-12 by
/// populating `mvhd.duration`, `tkhd.duration`, and `mdhd.duration` inside `moov` with the full
/// track length while ALSO providing `mvex` + `sidx` + `moof`/`mdat` fragments of the full track
/// length. Apple CoreMedia sums `moov` duration + fragment durations, producing 2× duration
/// (e.g. a 4:00 track shown as 8:00 on the Lock Screen with 4 minutes of trailing silence).
///
/// Safety guarantees:
/// - Only modifies files whose `moov` contains both `mvex` (fragmented MP4 marker) and a `trak`
///   with an empty `stts` table (`entry_count == 0`, proving `moov` contains zero samples).
/// - Regular non-fragmented `.m4a`/AAC files are never touched.
/// - Pure in-place zeroing: byte length and all box/`sidx`/`moof` offsets remain 100% identical.
///
/// Returns `true` if at least one non-zero duration field was zeroed.
pub fn patch_fmp4_moov_durations_in_place(buf: &mut [u8]) -> bool {
    let top_boxes = iter_child_boxes(buf, 0, buf.len());
    let Some(moov) = top_boxes.into_iter().find(|b| &b.fourcc == b"moov") else {
        return false;
    };

    let moov_children = iter_child_boxes(buf, moov.payload_start, moov.end);
    let has_mvex = moov_children.iter().any(|b| &b.fourcc == b"mvex");
    if !has_mvex {
        return false;
    }

    let traks: Vec<BoxSpan> = moov_children
        .iter()
        .copied()
        .filter(|b| &b.fourcc == b"trak")
        .collect();
    if traks.is_empty() || !traks.iter().all(|&t| trak_has_empty_stts(buf, t)) {
        return false;
    }

    let mut changed = false;

    for child in moov_children {
        match &child.fourcc {
            b"mvhd" => {
                // FullBox payload: ver(1)+flags(3) + creation(4/8) + mod(4/8) + timescale(4) + duration(4/8)
                if zero_fullbox_duration(buf, child, 16, 24) {
                    changed = true;
                }
            }
            b"trak" => {
                let trak_children = iter_child_boxes(buf, child.payload_start, child.end);
                for tc in trak_children {
                    match &tc.fourcc {
                        b"tkhd" => {
                            // FullBox payload: ver(1)+flags(3) + creation(4/8) + mod(4/8) + track_id(4) + reserved(4) + duration(4/8)
                            if zero_fullbox_duration(buf, tc, 20, 28) {
                                changed = true;
                            }
                        }
                        b"mdia" => {
                            let mdia_children = iter_child_boxes(buf, tc.payload_start, tc.end);
                            for mc in mdia_children {
                                if &mc.fourcc == b"mdhd"
                                    && zero_fullbox_duration(buf, mc, 16, 24)
                                {
                                    changed = true;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    changed
}

/// Fast, idempotent on-disk healer for already-downloaded offline or cached YouTube `.m4a` files.
/// Reads at most the first 16 KiB; writes back only if a YouTube fMP4 `moov` duration needed zeroing.
pub fn patch_fmp4_file_in_place(path: &Path) -> io::Result<bool> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut header = vec![0u8; MAX_IN_PLACE_HEADER_SCAN_BYTES];
    let n = file.read(&mut header)?;
    header.truncate(n);
    if header.len() < 32 {
        return Ok(false);
    }

    // Quickly verify the `moov` end offset before patching so we only write back the exact `moov` span.
    let moov_span = iter_child_boxes(&header, 0, header.len())
        .into_iter()
        .find(|b| &b.fourcc == b"moov");
    let Some(moov) = moov_span else {
        return Ok(false);
    };

    if !patch_fmp4_moov_durations_in_place(&mut header) {
        return Ok(false);
    }

    file.seek(SeekFrom::Start(moov.start as u64))?;
    file.write_all(&header[moov.start..moov.end])?;
    file.flush()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(payload);
        out
    }

    fn make_mvhd_v0(timescale: u32, duration: u32) -> Vec<u8> {
        let mut p = vec![0u8; 100];
        p[12..16].copy_from_slice(&timescale.to_be_bytes());
        p[16..20].copy_from_slice(&duration.to_be_bytes());
        make_box(b"mvhd", &p)
    }

    fn make_tkhd_v0(duration: u32) -> Vec<u8> {
        let mut p = vec![0u8; 84];
        p[20..24].copy_from_slice(&duration.to_be_bytes());
        make_box(b"tkhd", &p)
    }

    fn make_mdhd_v0(timescale: u32, duration: u32) -> Vec<u8> {
        let mut p = vec![0u8; 24];
        p[12..16].copy_from_slice(&timescale.to_be_bytes());
        p[16..20].copy_from_slice(&duration.to_be_bytes());
        make_box(b"mdhd", &p)
    }

    fn make_synthetic_mp4(include_mvex: bool, stts_entries: u32, duration: u32) -> Vec<u8> {
        let ftyp = make_box(b"ftyp", b"dash\0\0\0\0iso6mp41");

        let mut stts_payload = vec![0u8; 8];
        stts_payload[4..8].copy_from_slice(&stts_entries.to_be_bytes());
        let stts = make_box(b"stts", &stts_payload);
        let stbl = make_box(b"stbl", &stts);
        let minf = make_box(b"minf", &stbl);
        let mdhd = make_mdhd_v0(44_100, duration);
        let mut mdia_payload = Vec::new();
        mdia_payload.extend_from_slice(&mdhd);
        mdia_payload.extend_from_slice(&minf);
        let mdia = make_box(b"mdia", &mdia_payload);

        let tkhd = make_tkhd_v0(duration);
        let mut trak_payload = Vec::new();
        trak_payload.extend_from_slice(&tkhd);
        trak_payload.extend_from_slice(&mdia);
        let trak = make_box(b"trak", &trak_payload);

        let mvhd = make_mvhd_v0(44_100, duration);
        let mut moov_payload = Vec::new();
        moov_payload.extend_from_slice(&mvhd);
        if include_mvex {
            let trex = make_box(b"trex", &[0u8; 24]);
            let mvex = make_box(b"mvex", &trex);
            moov_payload.extend_from_slice(&mvex);
        }
        moov_payload.extend_from_slice(&trak);
        let moov = make_box(b"moov", &moov_payload);

        let sidx = make_box(b"sidx", &[0u8; 40]);

        let mut file = Vec::new();
        file.extend_from_slice(&ftyp);
        file.extend_from_slice(&moov);
        file.extend_from_slice(&sidx);
        file
    }

    #[test]
    fn patches_youtube_fmp4_moov_durations_to_zero_without_changing_size() {
        let mut bytes = make_synthetic_mp4(true, 0, 9_397_248);
        let orig_len = bytes.len();

        assert!(patch_fmp4_moov_durations_in_place(&mut bytes));
        assert_eq!(bytes.len(), orig_len);
        // Second call is idempotent and reports no further changes.
        assert!(!patch_fmp4_moov_durations_in_place(&mut bytes));

        // Verify mvhd, tkhd, mdhd durations are all zeroed.
        let moov = iter_child_boxes(&bytes, 0, bytes.len())
            .into_iter()
            .find(|b| &b.fourcc == b"moov")
            .unwrap();
        let children = iter_child_boxes(&bytes, moov.payload_start, moov.end);
        let mvhd = children.iter().find(|b| &b.fourcc == b"mvhd").unwrap();
        assert_eq!(read_u32_be(&bytes, mvhd.payload_start + 16), Some(0));
        assert_eq!(read_u32_be(&bytes, mvhd.payload_start + 12), Some(44_100));

        let trak = children.iter().find(|b| &b.fourcc == b"trak").unwrap();
        let tchildren = iter_child_boxes(&bytes, trak.payload_start, trak.end);
        let tkhd = tchildren.iter().find(|b| &b.fourcc == b"tkhd").unwrap();
        assert_eq!(read_u32_be(&bytes, tkhd.payload_start + 20), Some(0));

        let mdia = tchildren.iter().find(|b| &b.fourcc == b"mdia").unwrap();
        let mchildren = iter_child_boxes(&bytes, mdia.payload_start, mdia.end);
        let mdhd = mchildren.iter().find(|b| &b.fourcc == b"mdhd").unwrap();
        assert_eq!(read_u32_be(&bytes, mdhd.payload_start + 16), Some(0));
    }

    #[test]
    fn leaves_regular_non_fragmented_m4a_untouched() {
        let mut bytes = make_synthetic_mp4(false, 42, 9_397_248);
        let orig = bytes.clone();
        assert!(!patch_fmp4_moov_durations_in_place(&mut bytes));
        assert_eq!(bytes, orig);
    }

    #[test]
    fn leaves_mvex_file_with_non_empty_stts_untouched() {
        let mut bytes = make_synthetic_mp4(true, 10, 9_397_248);
        let orig = bytes.clone();
        assert!(!patch_fmp4_moov_durations_in_place(&mut bytes));
        assert_eq!(bytes, orig);
    }

    #[test]
    fn heals_existing_offline_file_in_place_idempotently() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("track.m4a");
        let bytes = make_synthetic_mp4(true, 0, 9_400_320);
        std::fs::write(&path, &bytes).unwrap();

        assert!(patch_fmp4_file_in_place(&path).unwrap());
        assert!(!patch_fmp4_file_in_place(&path).unwrap());

        let patched = std::fs::read(&path).unwrap();
        assert_eq!(patched.len(), bytes.len());
    }
}
