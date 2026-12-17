/// Minimal Annex-B H.264 parser.
///
/// The host asks FFmpeg to insert access unit delimiters (`h264_metadata`
/// bitstream filter), so each video frame arrives as:
///   AUD | [SPS/PPS/SEI] | slice NALs...
///
/// We strip the AUD/SPS/PPS/SEI and send the client one clean access unit per
/// packet, plus the latest SPS/PPS as a separate codec-config packet.
#[derive(Clone, Debug)]
pub struct AccessUnit {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub sps: Option<Vec<u8>>,
    pub pps: Option<Vec<u8>>,
}

pub struct H264Parser {
    buffer: Vec<u8>,
    access_unit_nals: Vec<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    saw_aud: bool,
}

impl Default for H264Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl H264Parser {
    pub fn new() -> Self {
        Self {
            buffer: Vec::with_capacity(256 * 1024),
            access_unit_nals: Vec::new(),
            sps: None,
            pps: None,
            saw_aud: false,
        }
    }

    pub fn push(&mut self, data: &[u8]) -> Vec<AccessUnit> {
        let mut out = Vec::new();
        self.buffer.extend_from_slice(data);

        let starts = find_start_codes(&self.buffer);
        if starts.len() < 2 {
            if starts.is_empty() && self.buffer.len() > 1 << 20 {
                // No start code at all. Keep a few bytes in case a code is split.
                let keep = self.buffer.len().saturating_sub(3);
                self.buffer.drain(..keep);
            }
            return out;
        }

        for window in starts.windows(2) {
            let (pos, len) = window[0];
            let (next_pos, _) = window[1];
            let nal_start = pos + len;
            let mut nal_end = next_pos;
            while nal_end > nal_start && self.buffer[nal_end - 1] == 0 {
                nal_end -= 1;
            }
            if nal_end > nal_start {
                let nal = self.buffer[nal_start..nal_end].to_vec();
                self.process_nal(&nal, &mut out);
            }
        }

        // Keep the final, possibly incomplete, NAL in the buffer.
        let keep_from = starts.last().map(|&(pos, _)| pos).unwrap_or(0);
        self.buffer.drain(..keep_from);
        out
    }

    pub fn flush(&mut self) -> Vec<AccessUnit> {
        let mut out = Vec::new();
        let starts = find_start_codes(&self.buffer);
        if let Some(&(pos, len)) = starts.last() {
            let nal_start = pos + len;
            let mut nal_end = self.buffer.len();
            while nal_end > nal_start && self.buffer[nal_end - 1] == 0 {
                nal_end -= 1;
            }
            if nal_end > nal_start {
                let nal = self.buffer[nal_start..nal_end].to_vec();
                self.process_nal(&nal, &mut out);
            }
        }
        self.emit(&mut out);
        self.buffer.clear();
        out
    }

    fn process_nal(&mut self, nal: &[u8], out: &mut Vec<AccessUnit>) {
        if nal.is_empty() {
            return;
        }
        match nal[0] & 0x1f {
            7 => self.sps = Some(nal.to_vec()),
            8 => self.pps = Some(nal.to_vec()),
            9 => {
                self.saw_aud = true;
                self.emit(out);
            }
            // SEI and filler data are not needed by the decoder.
            6 | 12 => {}
            1..=5 => {
                // Safety net in case AUD insertion is unavailable: the first
                // bit of first_mb_in_slice is 1 when it equals zero, which is
                // the first slice of a new picture.
                if !self.saw_aud && nal.len() > 1 && (nal[1] & 0x80) != 0 && self.has_vcl() {
                    self.emit(out);
                }
                self.access_unit_nals.push(nal.to_vec());
            }
            _ => {}
        }
    }

    fn has_vcl(&self) -> bool {
        self.access_unit_nals
            .iter()
            .any(|nal| matches!(nal[0] & 0x1f, 1..=5))
    }

    fn emit(&mut self, out: &mut Vec<AccessUnit>) {
        if self.access_unit_nals.is_empty() {
            return;
        }
        let mut data = Vec::with_capacity(self.access_unit_nals.iter().map(|n| n.len() + 4).sum());
        let mut keyframe = false;
        for nal in &self.access_unit_nals {
            if let Some(header) = nal.first() {
                if header & 0x1f == 5 {
                    keyframe = true;
                }
            }
            data.extend_from_slice(&[0, 0, 0, 1]);
            data.extend_from_slice(nal);
        }
        out.push(AccessUnit {
            data,
            keyframe,
            sps: self.sps.clone(),
            pps: self.pps.clone(),
        });
        self.access_unit_nals.clear();
    }
}

fn find_start_codes(data: &[u8]) -> Vec<(usize, usize)> {
    let mut result = Vec::new();
    let mut i = 0usize;
    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let (pos, len) = if i > 0 && data[i - 1] == 0 {
                (i - 1, 4)
            } else {
                (i, 3)
            };
            if result.last().map(|&(p, _)| p < pos).unwrap_or(true) {
                result.push((pos, len));
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    result
}
