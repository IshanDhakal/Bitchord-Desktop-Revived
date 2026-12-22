//! Local Dolby MP4s: verify the program before scanning its audio payloads,
//! and read the length without decoding the track during a library scan.
use crate::video::{be32, be64};
use std::io::{Read, Seek, SeekFrom};

fn bounds(header: &[u8], left: u64) -> Option<(u64, u64)> {
    let (start, end) = match be32(header, 0)? {
        0 => (8, left),
        1 => (16, be64(header, 8)?),
        n => (8, u64::from(n)),
    };
    (start <= end && end <= left).then_some((start, end))
}

// Unlike a buffered head, the complete file must not hide a second track
// behind an extended-size box or an incomplete walk.
fn one<'a>(mut boxes: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    let mut found = None;
    while !boxes.is_empty() {
        let (start, end) = bounds(boxes, boxes.len() as u64)?;
        if &boxes[4..8] == kind && found.replace(&boxes[start as usize..end as usize]).is_some() {
            return None;
        }
        boxes = &boxes[end as usize..];
    }
    found
}

fn track(moov: &[u8]) -> Option<&[u8]> {
    let trak = one(moov, b"trak")?;
    let mdia = one(trak, b"mdia")?;
    if one(mdia, b"hdlr")?.get(8..12)? != b"soun" { return None; }
    let stsd = one(one(one(mdia, b"minf")?, b"stbl")?, b"stsd")?;
    if be32(stsd, 4)? != 1 { return None; }
    let entry = stsd.get(8..)?;
    let (_, end) = bounds(entry, entry.len() as u64)?;
    (end == entry.len() as u64 && matches!(entry.get(4..8), Some(b"ec-3" | b"ac-3"))).then_some(trak)
}

pub(crate) fn single_dolby_track(file: &[u8]) -> bool {
    one(file, b"moov").and_then(track).is_some()
}

fn ticks(body: &[u8], v0: usize, v1: usize) -> Option<u64> {
    match *body.first()? {
        0 => be32(body, v0).filter(|&n| n != u32::MAX).map(u64::from),
        1 => be64(body, v1).filter(|&n| n != u64::MAX),
        _ => None,
    }
}

// For fragmented DASH with an empty mdhd, the final decode time plus
// the duration of its run gives the length. Leave unfamiliar tables unknown.
fn fragment_end(moof: &[u8], id: u32, default: Option<u32>, previous: u64) -> Option<u64> {
    let traf = one(moof, b"traf")?;
    let tfhd = one(traf, b"tfhd")?;
    if be32(tfhd, 4)? != id { return None; }
    let flags = be32(tfhd, 0)?;
    let at = 8 + 8 * usize::from(flags & 1 != 0) + 4 * usize::from(flags & 2 != 0);
    let duration = if flags & 8 != 0 { Some(be32(tfhd, at)?) } else { default };
    let base = match one(traf, b"tfdt") {
        Some(time) => ticks(time, 4, 4)?,
        None => previous,
    };
    let run = one(traf, b"trun")?;
    let flags = be32(run, 0)?;
    let count = be32(run, 4)? as usize;
    let at = 8 + 4 * (flags & 5).count_ones() as usize;
    let stride = 4 * (flags & 0xf00).count_ones() as usize;
    let entries = run.get(at..)?;
    if count == 0 || entries.len() != count.checked_mul(stride)? { return None; }
    if flags & 0x100 == 0 {
        let step = duration.filter(|&n| n != 0)?;
        base.checked_add(count as u64 * u64::from(step))
    } else {
        entries.chunks_exact(stride).try_fold(base, |t, entry| t.checked_add(u64::from(be32(entry, 0)?)))
    }
}

pub(crate) fn duration(path: &std::path::Path) -> Option<u32> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut at = 0;
    let mut budget = 8 * 1024 * 1024u64;
    let mut moov = None;
    let mut fragments = Vec::new();
    // Bound both seeks and bytes, even for files made of tiny boxes.
    for _ in 0..32_768 {
        if at == len { break; }
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut header = [0; 16];
        file.read_exact(&mut header[..8]).ok()?;
        if be32(&header, 0)? == 1 { file.read_exact(&mut header[8..]).ok()?; }
        let (start, end) = bounds(&header, len - at)?;
        budget = budget.checked_sub(start)?;
        let size = end - start;
        match &header[4..8] {
            b"moov" => {
                if moov.is_some() { return None; }
                budget = budget.checked_sub(size)?;
                let mut bytes = vec![0; size as usize];
                file.read_exact(&mut bytes).ok()?;
                moov = Some(bytes);
            }
            b"moof" => fragments.push((at + start, size)),
            _ => {}
        }
        at += end;
    }
    if at != len { return None; }
    let moov = moov?;
    let trak = track(&moov)?;
    let mdhd = one(one(trak, b"mdia")?, b"mdhd")?;
    let scale = super::mp4_timescale(mdhd)?;
    let seconds = |n: u64, rate: u32| u32::try_from(n.checked_div(u64::from(rate))?).ok();
    if let Some(n) = ticks(mdhd, 16, 24).filter(|&n| n > 0) {
        return seconds(n, scale);
    }
    let mvex = one(&moov, b"mvex")?;
    if let Some(n) = one(mvex, b"mehd").and_then(|b| ticks(b, 4, 4)).filter(|&n| n > 0) {
        return seconds(n, super::mp4_timescale(one(&moov, b"mvhd")?)?);
    }
    let tkhd = one(trak, b"tkhd")?;
    let id = be32(tkhd, match *tkhd.first()? { 0 => 12, 1 => 20, _ => return None })?;
    let default = one(mvex, b"trex").filter(|t| be32(t, 4) == Some(id)).and_then(|t| be32(t, 12));
    let mut end = 0;
    let mut body = Vec::new();
    for (offset, size) in fragments {
        budget = budget.checked_sub(size)?;
        file.seek(SeekFrom::Start(offset)).ok()?;
        body.resize(size as usize, 0);
        file.read_exact(&mut body).ok()?;
        end = fragment_end(&body, id, default, end)?;
    }
    if end == 0 { return None; }
    seconds(end, scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat()
    }

    fn audio(duration: u32) -> Vec<u8> {
        let mut tkhd = [0; 16];
        tkhd[15] = 1;
        let mut mdhd = [0; 20];
        mdhd[12..16].copy_from_slice(&48_000u32.to_be_bytes());
        mdhd[16..].copy_from_slice(&duration.to_be_bytes());
        let entry = atom(b"ec-3", &[0; 28]);
        let stsd = atom(b"stsd", &[&b"\0\0\0\0\0\0\0\x01"[..], &entry].concat());
        let minf = atom(b"minf", &atom(b"stbl", &stsd));
        let hdlr = atom(b"hdlr", b"\0\0\0\0\0\0\0\0soun");
        let mdia = atom(b"mdia", &[atom(b"mdhd", &mdhd), hdlr, minf].concat());
        atom(b"trak", &[atom(b"tkhd", &tkhd), mdia].concat())
    }

    #[test]
    fn a_large_size_box_cannot_hide_another_program() {
        let free = [&b"\0\0\0\x01free"[..], &16u64.to_be_bytes()].concat();
        let mut body = [audio(1_104_384), free].concat();
        assert!(single_dolby_track(&atom(b"moov", &body)));
        body.extend(audio(1_104_384));
        assert!(!single_dolby_track(&atom(b"moov", &body)));
        body.truncate(body.len() - 1);
        assert!(!single_dolby_track(&atom(b"moov", &body)));
    }

    #[test]
    fn index_reads_the_media_header_or_fragment_times_without_reading_audio() {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_owned();
        // Sparse mdat exceeds the entire metadata budget, with moov at the end.
        file.write_all(&[&0x0100_0000u32.to_be_bytes()[..], b"mdat"].concat()).unwrap();
        file.seek(SeekFrom::Start(0x0100_0000)).unwrap();
        file.write_all(&atom(b"moov", &audio(816_000))).unwrap();
        assert_eq!(duration(&path), Some(17));
        let moov = atom(b"moov", &[audio(0), atom(b"mvex", &[])].concat());
        std::fs::write(&path, &moov).unwrap();
        assert_eq!(duration(&path), None);
        let tfhd = atom(b"tfhd", b"\0\x02\0\x08\0\0\0\x01\0\0\x06\0");
        let tfdt = atom(b"tfdt", &[&b"\x01\0\0\0"[..], &960_000u64.to_be_bytes()].concat());
        let run = atom(b"trun", b"\0\0\0\x01\0\0\0\x5e\0\0\0\0");
        let traf = atom(b"traf", &[tfhd, tfdt, run].concat());
        std::fs::write(&path, [moov, atom(b"moof", &traf)].concat()).unwrap();
        assert_eq!(duration(&path), Some(23));
        assert_eq!(fragment_end(&traf, 2, None, 0), None);
        assert_eq!(fragment_end(&traf.repeat(2), 1, None, 0), None);
        let mut bad_tkhd = [0; 16];
        bad_tkhd[0] = 2;
        bad_tkhd[15] = 1;
        let bad_trak = atom(b"trak", &[atom(b"tkhd", &bad_tkhd), audio(0)[32..].to_vec()].concat());
        let bad_moov = atom(b"moov", &[bad_trak, atom(b"mvex", &[])].concat());
        std::fs::write(&path, [bad_moov, atom(b"moof", &traf)].concat()).unwrap();
        assert_eq!(duration(&path), None);
    }
}
