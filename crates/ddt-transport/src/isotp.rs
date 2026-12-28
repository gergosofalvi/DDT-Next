//! ISO-TP framing as DDT4All does it on an ELM327 with `AT CAF0`
//! (`ELM.send_can` in `core/elm/elm.py`): the application builds the PCI bytes
//! and reassembles the answer from the raw frames the adapter prints.

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FrameError {
    #[error("no answer")]
    NoData,
    #[error("first frame only (flow control failed)")]
    FirstFrameOnly,
    #[error("unexpected frame type")]
    Unexpected,
    #[error("frame lost or out of order")]
    Sequence,
    #[error("answer shorter than announced")]
    Short,
}

/// Split a request into the hex frames to send (single frame, or first frame
/// plus consecutive frames).
pub fn frames_for(request: &[u8]) -> Vec<String> {
    let hex: String = request.iter().map(|b| format!("{b:02X}")).collect();
    let n = request.len();
    if n < 8 {
        return vec![format!("{n:02X}{hex}")];
    }
    let mut out = Vec::new();
    let len3 = format!("{n:03X}");
    let len3 = &len3[len3.len() - 3..];
    out.push(format!("1{len3}{}", &hex[..12]));
    let mut rest = &hex[12..];
    let mut seq = 1u32;
    while !rest.is_empty() {
        let take = rest.len().min(14);
        out.push(format!("2{:X}{}", seq % 16, &rest[..take]));
        rest = &rest[take..];
        seq += 1;
    }
    out
}

/// Keep the hex data lines of an adapter answer, dropping the echo of `sent`,
/// flow-control frames and status text.
pub fn data_lines(answer: &str, sent: &str) -> Vec<String> {
    answer
        .split('\n')
        .map(|s| s.trim().replace(' ', ""))
        .filter(|s| !s.is_empty() && s != sent)
        .filter(|s| s.chars().all(|c| c.is_ascii_hexdigit()))
        .filter(|s| !s.starts_with('3'))
        .collect()
}

fn nib(s: &str, i: usize) -> Option<usize> {
    usize::from_str_radix(s.get(i..i + 1)?, 16).ok()
}

fn bytes_of(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2)
        .filter_map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok())
        .collect()
}

/// Reassemble the answer from the received frames (phase 2 of `send_can`).
pub fn reassemble(mut frames: Vec<String>, request_sid: u8) -> Result<Vec<u8>, FrameError> {
    if frames.is_empty() {
        return Err(FrameError::NoData);
    }
    // 7F xx 78 (response pending) followed by the real answer.
    if frames.len() > 1 && frames[0].starts_with("037F") && frames[0].get(6..8) == Some("78") {
        frames.remove(0);
    }
    let multi = |first: usize, frames: &[String]| -> Result<Vec<u8>, FrameError> {
        let ff = &frames[first];
        let nbytes = usize::from_str_radix(ff.get(1..4).ok_or(FrameError::Unexpected)?, 16)
            .map_err(|_| FrameError::Unexpected)?;
        let mut data = ff.get(4..16).unwrap_or("").to_string();
        for (seq, fr) in (1usize..).zip(frames[first + 1..].iter()) {
            if !fr.starts_with('2') {
                return Err(FrameError::Unexpected);
            }
            if nib(fr, 1) != Some(seq % 16) {
                return Err(FrameError::Sequence);
            }
            // the last frame can be shorter: not every ECU pads it
            data.push_str(fr.get(2..fr.len().min(16)).unwrap_or(""));
        }
        if data.len() / 2 < nbytes {
            return Err(FrameError::Short);
        }
        Ok(bytes_of(&data[..nbytes * 2]))
    };
    let single = |f: &str| -> Result<Vec<u8>, FrameError> {
        let n = nib(f, 1).ok_or(FrameError::Unexpected)?;
        let data = f.get(2..).unwrap_or("");
        if data.len() / 2 < n {
            return Err(FrameError::Short);
        }
        Ok(bytes_of(&data[..n * 2]))
    };

    if frames.len() == 1 {
        return match frames[0].chars().next() {
            Some('0') => single(&frames[0]),
            Some('1') => Err(FrameError::FirstFrameOnly),
            _ => Err(FrameError::Unexpected),
        };
    }
    match frames[0].chars().next() {
        Some('0') => {
            // Several single frames: an ECU that broadcasts on its answer id.
            // Pick the one that answers this request (SID + 0x40 or 7F).
            let pos = request_sid.wrapping_add(0x40);
            for f in &frames {
                if !f.starts_with('0') {
                    continue;
                }
                if let Ok(b) = single(f) {
                    if b.first() == Some(&pos) || b.first() == Some(&0x7F) {
                        return Ok(b);
                    }
                }
            }
            if let Some(i) = frames.iter().position(|f| f.starts_with('1')) {
                return multi(i, &frames);
            }
            single(&frames[0])
        }
        Some('1') => multi(0, &frames),
        _ => Err(FrameError::Unexpected),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_last_frame_without_padding() {
        let f = ["100B620201019015", "210A0B0C0D0E"].map(String::from);
        let r = reassemble(f.to_vec(), 0x22).unwrap();
        assert_eq!(r, [0x62, 2, 1, 1, 0x90, 0x15, 10, 11, 12, 13, 14]);
        let short = ["100B620201019015", "210A0B0C0D"].map(String::from);
        assert_eq!(reassemble(short.to_vec(), 0x22), Err(FrameError::Short));
    }

    #[test]
    fn single_and_multi_framing() {
        assert_eq!(frames_for(&[0x22, 0xF1, 0x90]), vec!["0322F190"]);
        let req: Vec<u8> = (0..10).collect();
        assert_eq!(frames_for(&req), vec!["100A000102030405", "2106070809"]);
    }

    #[test]
    fn reassembles_multi_frame() {
        let lines = data_lines(
            "0322F190\n101462F190565831\n2132333435363738\n2239303132333435\n",
            "0322F190",
        );
        let r = reassemble(lines, 0x22).unwrap();
        assert_eq!(r.len(), 0x14);
        assert_eq!(&r[..3], &[0x62, 0xF1, 0x90]);
        assert_eq!(r[r.len() - 1], 0x35);
    }

    #[test]
    fn picks_answer_among_broadcasts() {
        let lines = vec!["0461AA0000".to_string(), "037F2231".to_string()];
        assert_eq!(reassemble(lines, 0x22).unwrap(), vec![0x7F, 0x22, 0x31]);
    }

    #[test]
    fn response_pending_is_skipped() {
        let lines = vec!["037F2278".to_string(), "0462F19001".to_string()];
        assert_eq!(
            reassemble(lines, 0x22).unwrap(),
            vec![0x62, 0xF1, 0x90, 0x01]
        );
    }

    #[test]
    fn lost_frame_is_an_error() {
        let lines = vec![
            "101462F190565831".to_string(),
            "2232333435363738".to_string(),
        ];
        assert_eq!(reassemble(lines, 0x22), Err(FrameError::Sequence));
    }
}
