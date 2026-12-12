//! VT parser (DEC ANSI state machine) with a SIMD fast path for plain text.
//!
//! The state machine follows Paul Williams' DEC parser and matches the behavior
//! of the `vte` crate for everything odango handles; `vte` is used as the
//! reference in differential tests. In the ground state, runs of printable
//! ASCII are found with SIMD (`odango-simd`) and handed to
//! [`Handler::print_ascii`] in one call, which is where most output goes.

use odango_simd::{printable_ascii_run, text_run};

pub const MAX_PARAMS: usize = 32;
const MAX_INTERMEDIATES: usize = 2;
const MAX_OSC_PARAMS: usize = 16;
const MAX_OSC_BYTES: usize = 1 << 20;
/// DCS / APC payloads (Sixel images, Kitty graphics chunks) longer than this
/// are dropped.
const MAX_STRING_BYTES: usize = 64 << 20;

/// CSI parameters: up to [`MAX_PARAMS`] values grouped into parameters with
/// colon-separated subparameters (`38:2::r:g:b`).
#[derive(Clone, Default)]
pub struct Params {
    values: [u16; MAX_PARAMS],
    /// For the first value of each group: number of values in the group.
    group_len: [u8; MAX_PARAMS],
    len: usize,
    /// Values already in the current (open) group.
    current: usize,
}

impl Params {
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    #[inline]
    pub fn is_full(&self) -> bool {
        self.len == MAX_PARAMS
    }

    #[inline]
    fn clear(&mut self) {
        self.len = 0;
        self.current = 0;
    }

    /// Start a new group with `v`.
    #[inline]
    pub(crate) fn push(&mut self, v: u16) {
        self.group_len[self.len - self.current] = self.current as u8 + 1;
        self.values[self.len] = v;
        self.current = 0;
        self.len += 1;
    }

    /// Add `v` as a subparameter of the current group.
    #[inline]
    pub(crate) fn extend(&mut self, v: u16) {
        self.group_len[self.len - self.current] = self.current as u8 + 1;
        self.values[self.len] = v;
        self.current += 1;
        self.len += 1;
    }

    /// Iterate over groups; each item is `[value, subparams...]`.
    pub fn iter(&self) -> ParamsIter<'_> {
        ParamsIter {
            params: self,
            index: 0,
        }
    }
}

impl std::fmt::Debug for Params {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

pub struct ParamsIter<'a> {
    params: &'a Params,
    index: usize,
}

impl<'a> Iterator for ParamsIter<'a> {
    type Item = &'a [u16];

    #[inline]
    fn next(&mut self) -> Option<&'a [u16]> {
        if self.index >= self.params.len {
            return None;
        }
        let n = self.params.group_len[self.index] as usize;
        let group = &self.params.values[self.index..self.index + n];
        self.index += n;
        Some(group)
    }
}

/// Receives parsed actions.
pub trait Handler {
    fn print(&mut self, c: char);
    /// A run of printable ASCII (`0x20..=0x7e`).
    fn print_ascii(&mut self, s: &[u8]) {
        for &b in s {
            self.print(b as char);
        }
    }
    /// A run of decoded non-ASCII characters. C1 controls are not filtered
    /// out: the handler skips what it cannot print, as with [`Handler::print`].
    fn print_chars(&mut self, s: &[char]) {
        for &c in s {
            self.print(c);
        }
    }
    fn execute(&mut self, byte: u8);
    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char);
    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8);
    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool);
    /// A complete DCS (`kind == b'P'`) or APC (`kind == b'_'`) string, without
    /// the introducer and the terminator. DCS parameters are left in `data`.
    fn string_dispatch(&mut self, kind: u8, data: &[u8]) {
        let _ = (kind, data);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    OscString,
    /// SOS and PM strings (and oversized DCS / APC): ignored until terminated.
    IgnoredString,
    /// DCS and APC strings: collected and handed to `string_dispatch`.
    CollectString,
}

pub struct Parser {
    state: State,
    params: Params,
    param: u16,
    intermediates: [u8; MAX_INTERMEDIATES],
    intermediate_len: usize,
    ignoring: bool,
    osc: Vec<u8>,
    osc_bounds: [usize; MAX_OSC_PARAMS],
    osc_params: usize,
    /// The DCS / APC string being collected and its introducer.
    string: Vec<u8>,
    string_kind: u8,
    /// Incomplete UTF-8 sequence carried over between `advance` calls.
    utf8: [u8; 4],
    utf8_len: u8,
}

impl Parser {
    pub(crate) fn save(&self, w: &mut crate::snapshot::W) {
        w.u8(self.state as u8);
        for v in self.params.values {
            w.u16(v);
        }
        w.bytes(&self.params.group_len);
        w.usize(self.params.len);
        w.usize(self.params.current);
        w.u16(self.param);
        w.bytes(&self.intermediates);
        w.usize(self.intermediate_len);
        w.bool(self.ignoring);
        w.bytes(&self.osc);
        for b in self.osc_bounds {
            w.usize(b);
        }
        w.usize(self.osc_params);
        w.bytes(&self.string);
        w.u8(self.string_kind);
        w.bytes(&self.utf8);
        w.u8(self.utf8_len);
    }

    pub(crate) fn load(r: &mut crate::snapshot::R) -> Option<Self> {
        use State::*;
        let tag = r.u8()?;
        let state = [
            Ground,
            Escape,
            EscapeIntermediate,
            CsiEntry,
            CsiParam,
            CsiIntermediate,
            CsiIgnore,
            OscString,
            IgnoredString,
            CollectString,
        ]
        .into_iter()
        .find(|s| *s as u8 == tag)?;
        let mut params = Params::default();
        for v in &mut params.values {
            *v = r.u16()?;
        }
        params.group_len = r.bytes()?.try_into().ok()?;
        params.len = r.usize()?;
        params.current = r.usize()?;
        if params.len > MAX_PARAMS || params.current > params.len {
            return None;
        }
        let param = r.u16()?;
        let intermediates = r.bytes()?.try_into().ok()?;
        let intermediate_len = r.usize()?;
        let ignoring = r.bool()?;
        let osc = r.bytes()?.to_vec();
        let mut osc_bounds = [0; MAX_OSC_PARAMS];
        for b in &mut osc_bounds {
            *b = r.usize()?;
        }
        let osc_params = r.usize()?;
        let string = r.bytes()?.to_vec();
        let string_kind = r.u8()?;
        let utf8 = r.bytes()?.try_into().ok()?;
        let utf8_len = r.u8()?;
        if intermediate_len > MAX_INTERMEDIATES
            || osc_params >= MAX_OSC_PARAMS
            || utf8_len > 4
            || string.len() > MAX_STRING_BYTES
            // Only the bounds of the OSC being read count (the others are
            // stale), and they must split it in order.
            || !osc_bounds[..osc_params].is_sorted()
            || osc_bounds[..osc_params].iter().any(|&b| b > osc.len())
        {
            return None;
        }
        Some(Self {
            state,
            params,
            param,
            intermediates,
            intermediate_len,
            ignoring,
            osc,
            osc_bounds,
            osc_params,
            string,
            string_kind,
            utf8,
            utf8_len,
        })
    }
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    pub fn new() -> Self {
        Self {
            state: State::Ground,
            params: Params::default(),
            param: 0,
            intermediates: [0; MAX_INTERMEDIATES],
            intermediate_len: 0,
            ignoring: false,
            osc: Vec::new(),
            osc_bounds: [0; MAX_OSC_PARAMS],
            osc_params: 0,
            string: Vec::new(),
            string_kind: 0,
            utf8: [0; 4],
            utf8_len: 0,
        }
    }

    pub fn advance<H: Handler>(&mut self, h: &mut H, bytes: &[u8]) {
        let mut i = 0;
        while i < bytes.len() {
            if self.state != State::Ground {
                i += self.advance_byte(h, &bytes[i..]);
                continue;
            }
            if self.utf8_len > 0 {
                i += self.finish_utf8(h, &bytes[i..]);
                continue;
            }
            let rest = &bytes[i..];
            // Fast path 1: printable ASCII.
            let n = printable_ascii_run(rest);
            if n > 0 {
                h.print_ascii(&rest[..n]);
                i += n;
                continue;
            }
            let b = rest[0];
            if b >= 0x80 {
                // Fast path 2: text containing UTF-8.
                let n = text_run(rest);
                let at_end = i + n == bytes.len();
                self.print_utf8(h, &rest[..n], at_end);
                i += n;
                continue;
            }
            // Fast path 3: a whole CSI sequence in this chunk (SGR, cursor
            // moves): read it in one go instead of a state per byte.
            if b == 0x1b {
                let n = self.csi_whole(h, rest);
                if n > 0 {
                    i += n;
                    continue;
                }
            }
            self.ground_control(h, b);
            i += 1;
        }
    }

    /// `ESC [` + optional private marker + digits, `;` and `:` + final
    /// byte, all in `s`: dispatch it and return its length. Anything else
    /// (intermediates, controls inside, too many parameters, a sequence cut
    /// by the chunk end) returns 0 and goes through the state machine,
    /// which gives the same result for what this accepts.
    #[inline]
    fn csi_whole<H: Handler>(&mut self, h: &mut H, s: &[u8]) -> usize {
        if s.len() < 3 || s[1] != b'[' {
            return 0;
        }
        self.params.clear();
        let mut param: u16 = 0;
        let mut i = 2;
        let mut marker = 0;
        if matches!(s[2], 0x3c..=0x3f) {
            self.intermediates[0] = s[2];
            marker = 1;
            i = 3;
        }
        while let Some(&b) = s.get(i) {
            match b {
                b'0'..=b'9' => {
                    param = param.saturating_mul(10).saturating_add((b - b'0') as u16);
                }
                b';' | b':' => {
                    // Leave room for the last one; the state machine
                    // handles overflowing lists.
                    if self.params.len() >= MAX_PARAMS - 1 {
                        return 0;
                    }
                    if b == b';' {
                        self.params.push(param);
                    } else {
                        self.params.extend(param);
                    }
                    param = 0;
                }
                0x40..=0x7e => {
                    self.params.push(param);
                    h.csi_dispatch(
                        &self.params,
                        &self.intermediates[..marker],
                        false,
                        b as char,
                    );
                    return i + 1;
                }
                _ => return 0,
            }
            i += 1;
        }
        0
    }

    #[inline]
    fn ground_control<H: Handler>(&mut self, h: &mut H, b: u8) {
        match b {
            0x1b => self.enter_escape(),
            0x7f => {}
            _ => h.execute(b),
        }
    }

    /// Print a run of non-control bytes that contains UTF-8.
    fn print_utf8<H: Handler>(&mut self, h: &mut H, chunk: &[u8], at_end: bool) {
        // Validate and decode in one pass; the first invalid or cut-off
        // sequence hands the rest to the `from_utf8` path below, which
        // decides how much to replace.
        let mut j = 0;
        while j < chunk.len() {
            if chunk[j] < 0x80 {
                let n = printable_ascii_run(&chunk[j..]);
                if n == 0 {
                    break;
                }
                h.print_ascii(&chunk[j..j + n]);
                j += n;
                continue;
            }
            // A run of non-ASCII characters, decoded once and handed over in
            // one call.
            let mut buf = ['\0'; 128];
            let mut n = 0;
            while n < buf.len() && j < chunk.len() && chunk[j] >= 0x80 {
                // Three-byte sequences (most of CJK) without the general checks.
                if let [b0 @ 0xe1..=0xef, b1, b2, ..] = chunk[j..]
                    && b0 != 0xed
                    && b1 & 0xc0 == 0x80
                    && b2 & 0xc0 == 0x80
                {
                    let u =
                        ((b0 & 0x0f) as u32) << 12 | ((b1 & 0x3f) as u32) << 6 | (b2 & 0x3f) as u32;
                    // SAFETY: E1-EC and EE-EF with two continuation bytes
                    // are always valid and never surrogates.
                    buf[n] = unsafe { char::from_u32_unchecked(u) };
                    n += 1;
                    j += 3;
                    continue;
                }
                match decode_utf8(&chunk[j..]) {
                    Some((c, len)) => {
                        buf[n] = c;
                        n += 1;
                        j += len;
                    }
                    None => break,
                }
            }
            if n == 0 {
                break;
            }
            h.print_chars(&buf[..n]);
        }
        if j < chunk.len() {
            self.print_utf8_checked(h, &chunk[j..], at_end);
        }
    }

    fn print_utf8_checked<H: Handler>(&mut self, h: &mut H, mut chunk: &[u8], at_end: bool) {
        while !chunk.is_empty() {
            match std::str::from_utf8(chunk) {
                Ok(s) => {
                    print_str(h, s);
                    return;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    // SAFETY: `from_utf8` validated this prefix.
                    print_str(h, unsafe { std::str::from_utf8_unchecked(&chunk[..valid]) });
                    match e.error_len() {
                        Some(len) => {
                            h.print(char::REPLACEMENT_CHARACTER);
                            chunk = &chunk[valid + len..];
                        }
                        None => {
                            // Incomplete sequence at the end of the chunk.
                            let tail = &chunk[valid..];
                            if at_end {
                                self.utf8[..tail.len()].copy_from_slice(tail);
                                self.utf8_len = tail.len() as u8;
                            } else {
                                h.print(char::REPLACEMENT_CHARACTER);
                            }
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Continue an incomplete UTF-8 sequence. Returns bytes consumed.
    fn finish_utf8<H: Handler>(&mut self, h: &mut H, bytes: &[u8]) -> usize {
        let need = utf8_len(self.utf8[0]);
        let mut consumed = 0;
        while (self.utf8_len as usize) < need {
            match bytes.get(consumed) {
                Some(&b) if (0x80..=0xbf).contains(&b) => {
                    self.utf8[self.utf8_len as usize] = b;
                    self.utf8_len += 1;
                    consumed += 1;
                }
                Some(_) => {
                    // Interrupted sequence: replace it and reprocess this byte normally.
                    self.utf8_len = 0;
                    h.print(char::REPLACEMENT_CHARACTER);
                    return consumed;
                }
                None => return consumed,
            }
        }
        let seq = &self.utf8[..need];
        self.utf8_len = 0;
        match std::str::from_utf8(seq) {
            Ok(s) => print_str(h, s),
            Err(_) => h.print(char::REPLACEMENT_CHARACTER),
        }
        consumed
    }

    #[inline]
    fn enter_escape(&mut self) {
        self.state = State::Escape;
        self.intermediate_len = 0;
        self.ignoring = false;
    }

    fn enter_csi(&mut self) {
        self.state = State::CsiEntry;
        self.params.clear();
        self.param = 0;
        self.intermediate_len = 0;
        self.ignoring = false;
    }

    #[inline]
    fn collect(&mut self, b: u8) {
        if self.intermediate_len == MAX_INTERMEDIATES {
            self.ignoring = true;
        } else {
            self.intermediates[self.intermediate_len] = b;
            self.intermediate_len += 1;
        }
    }

    #[inline]
    fn param_digit(&mut self, b: u8) {
        if self.params.is_full() {
            self.ignoring = true;
            return;
        }
        match b {
            b';' => {
                self.params.push(self.param);
                self.param = 0;
            }
            b':' => {
                self.params.extend(self.param);
                self.param = 0;
            }
            _ => {
                self.param = self
                    .param
                    .saturating_mul(10)
                    .saturating_add((b - b'0') as u16);
            }
        }
    }

    fn csi_dispatch<H: Handler>(&mut self, h: &mut H, b: u8) {
        if self.params.is_full() {
            self.ignoring = true;
        } else {
            self.params.push(self.param);
        }
        h.csi_dispatch(
            &self.params,
            &self.intermediates[..self.intermediate_len],
            self.ignoring,
            b as char,
        );
        self.state = State::Ground;
    }

    fn osc_start(&mut self) {
        self.state = State::OscString;
        self.osc.clear();
        self.osc_params = 0;
    }

    #[inline]
    fn osc_put(&mut self, b: u8) {
        if b == b';' && self.osc_params == 0 && self.osc == b"1337" {
            // iTerm2's OSC 1337 carries whole images: collected in bulk
            // like DCS / APC data, and handed over as string kind `]`.
            self.state = State::CollectString;
            self.string_kind = b']';
            self.string.clear();
            return;
        }
        if b == b';' && self.osc_params < MAX_OSC_PARAMS - 1 {
            // Record the end of the current parameter.
            self.osc_bounds[self.osc_params] = self.osc.len();
            self.osc_params += 1;
            return;
        }
        if self.osc.len() < MAX_OSC_BYTES {
            self.osc.push(b);
        }
    }

    fn osc_end<H: Handler>(&mut self, h: &mut H, bell_terminated: bool) {
        let mut slices: [&[u8]; MAX_OSC_PARAMS] = [&[]; MAX_OSC_PARAMS];
        let mut start = 0;
        for (i, slot) in slices.iter_mut().enumerate().take(self.osc_params) {
            let end = self.osc_bounds[i];
            *slot = &self.osc[start..end];
            start = end;
        }
        slices[self.osc_params] = &self.osc[start..];
        let n = self.osc_params + 1;
        // `vte` reports no parameters for an empty OSC.
        let n = if n == 1 && self.osc.is_empty() { 0 } else { n };
        h.osc_dispatch(&slices[..n], bell_terminated);
    }

    /// DCS / APC data (images): everything up to a terminator at once.
    /// Returns the bytes taken.
    #[cold]
    #[inline(never)]
    fn collect_string(&mut self, rest: &[u8]) -> usize {
        // OSC 1337 also ends with BEL.
        let bel = if self.string_kind == b']' { 0x07 } else { 0x1b };
        let n = rest
            .iter()
            .position(|&b| matches!(b, 0x1b | 0x18 | 0x1a) || b == bel)
            .unwrap_or(rest.len());
        if self.string.len() + n > MAX_STRING_BYTES {
            self.string = Vec::new();
            self.state = State::IgnoredString;
        } else {
            self.string.extend_from_slice(&rest[..n]);
        }
        n
    }

    #[cold]
    #[inline(never)]
    fn string_end<H: Handler>(&mut self, h: &mut H) {
        let data = std::mem::take(&mut self.string);
        h.string_dispatch(self.string_kind, &data);
        // Keep the allocation unless it was image-sized.
        if data.capacity() <= 1 << 16 {
            self.string = data;
            self.string.clear();
        }
    }

    /// The slow path: one byte through the state machine (non-ground states).
    /// Takes `bytes[0]` (DCS / APC data: up to the terminator) and returns
    /// how many bytes it took. Inlined into `advance` (escape-heavy output
    /// spends most time here).
    #[inline(always)]
    fn advance_byte<H: Handler>(&mut self, h: &mut H, bytes: &[u8]) -> usize {
        let b = bytes[0];
        // Transitions from any state.
        match b {
            0x18 | 0x1a => {
                if self.state == State::OscString {
                    self.osc_end(h, false);
                }
                // A cancelled DCS / APC is dropped.
                if self.state == State::CollectString {
                    self.string = Vec::new();
                }
                h.execute(b);
                self.state = State::Ground;
                return 1;
            }
            0x1b => {
                if self.state == State::OscString {
                    self.osc_end(h, false);
                }
                if self.state == State::CollectString {
                    self.string_end(h);
                }
                self.enter_escape();
                return 1;
            }
            _ => {}
        }

        match self.state {
            State::Ground => unreachable!("ground is handled by advance"),
            State::Escape => match b {
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => h.execute(b),
                0x20..=0x2f => {
                    self.collect(b);
                    self.state = State::EscapeIntermediate;
                }
                b'[' => self.enter_csi(),
                b']' => self.osc_start(),
                b'P' | b'_' => {
                    self.state = State::CollectString;
                    self.string_kind = b;
                    self.string.clear();
                }
                b'X' | b'^' => {
                    self.state = State::IgnoredString;
                    self.string_kind = b;
                }
                0x30..=0x7e => {
                    h.esc_dispatch(
                        &self.intermediates[..self.intermediate_len],
                        self.ignoring,
                        b,
                    );
                    self.state = State::Ground;
                }
                _ => {}
            },
            State::EscapeIntermediate => match b {
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => h.execute(b),
                0x20..=0x2f => self.collect(b),
                0x30..=0x7e => {
                    h.esc_dispatch(
                        &self.intermediates[..self.intermediate_len],
                        self.ignoring,
                        b,
                    );
                    self.state = State::Ground;
                }
                _ => {}
            },
            State::CsiEntry => match b {
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => h.execute(b),
                0x20..=0x2f => {
                    self.collect(b);
                    self.state = State::CsiIntermediate;
                }
                0x30..=0x3b => {
                    self.param_digit(b);
                    self.state = State::CsiParam;
                }
                0x3c..=0x3f => {
                    self.collect(b);
                    self.state = State::CsiParam;
                }
                0x40..=0x7e => self.csi_dispatch(h, b),
                _ => {}
            },
            State::CsiParam => match b {
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => h.execute(b),
                0x20..=0x2f => {
                    self.collect(b);
                    self.state = State::CsiIntermediate;
                }
                0x30..=0x3b => self.param_digit(b),
                0x3c..=0x3f => self.state = State::CsiIgnore,
                0x40..=0x7e => self.csi_dispatch(h, b),
                _ => {}
            },
            State::CsiIntermediate => match b {
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => h.execute(b),
                0x20..=0x2f => self.collect(b),
                0x30..=0x3f => self.state = State::CsiIgnore,
                0x40..=0x7e => self.csi_dispatch(h, b),
                _ => {}
            },
            State::CsiIgnore => match b {
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => h.execute(b),
                0x40..=0x7e => self.state = State::Ground,
                _ => {}
            },
            State::OscString => match b {
                0x07 => {
                    self.osc_end(h, true);
                    self.state = State::Ground;
                }
                0x00..=0x1f => {}
                _ => self.osc_put(b),
            },
            // An OSC 1337 too big to keep still ends with BEL.
            State::IgnoredString if b == 0x07 && self.string_kind == b']' => {
                self.state = State::Ground;
            }
            State::IgnoredString => {}
            State::CollectString if b == 0x07 && self.string_kind == b']' => {
                self.string_end(h);
                self.state = State::Ground;
            }
            State::CollectString => return self.collect_string(bytes),
        }
        1
    }
}

/// Print a valid UTF-8 string, using `print_ascii` for ASCII runs.
#[inline]
fn print_str<H: Handler>(h: &mut H, s: &str) {
    let bytes = s.as_bytes();
    let mut j = 0;
    while j < bytes.len() {
        let n = printable_ascii_run(&bytes[j..]);
        if n > 0 {
            h.print_ascii(&bytes[j..j + n]);
            j += n;
            continue;
        }
        // SAFETY: `j` is on a char boundary (ASCII runs end before a char start).
        let c = unsafe { s.get_unchecked(j..) }.chars().next().unwrap();
        h.print(c);
        j += c.len_utf8();
    }
}

/// One well-formed UTF-8 sequence at the start of `s` (not ASCII): the
/// character and its length. `None` for anything `from_utf8` would reject
/// or a sequence cut off by the end of `s`.
#[inline]
fn decode_utf8(s: &[u8]) -> Option<(char, usize)> {
    let cont = |i: usize| {
        s.get(i)
            .copied()
            .filter(|b| b & 0xc0 == 0x80)
            .map(|b| (b & 0x3f) as u32)
    };
    let b0 = *s.first()?;
    let second = |lo: u8, hi: u8| s.get(1).copied().filter(|b| (lo..=hi).contains(b));
    let (u, len) = match b0 {
        0xc2..=0xdf => (((b0 & 0x1f) as u32) << 6 | cont(1)?, 2),
        0xe0..=0xef => {
            let b1 = match b0 {
                0xe0 => second(0xa0, 0xbf)?,
                0xed => second(0x80, 0x9f)?,
                _ => second(0x80, 0xbf)?,
            };
            (
                ((b0 & 0x0f) as u32) << 12 | ((b1 & 0x3f) as u32) << 6 | cont(2)?,
                3,
            )
        }
        0xf0..=0xf4 => {
            let b1 = match b0 {
                0xf0 => second(0x90, 0xbf)?,
                0xf4 => second(0x80, 0x8f)?,
                _ => second(0x80, 0xbf)?,
            };
            let u =
                ((b0 & 0x07) as u32) << 18 | ((b1 & 0x3f) as u32) << 12 | cont(2)? << 6 | cont(3)?;
            (u, 4)
        }
        _ => return None,
    };
    // SAFETY: the checks above are UTF-8's: no overlongs (C0, C1, E0 80-9F,
    // F0 80-8F), no surrogates (ED A0-BF), nothing past U+10FFFF (F4 90+).
    Some((unsafe { char::from_u32_unchecked(u) }, len))
}

#[inline]
fn utf8_len(first: u8) -> usize {
    match first {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::decode_utf8;

    /// The first character of `s` per `from_utf8`, if it is whole and valid.
    fn oracle(s: &[u8]) -> Option<(char, usize)> {
        let valid = match std::str::from_utf8(s) {
            Ok(t) => t,
            Err(e) => std::str::from_utf8(&s[..e.valid_up_to()]).unwrap(),
        };
        valid.chars().next().map(|c| (c, c.len_utf8()))
    }

    #[test]
    fn decode_utf8_agrees_with_std() {
        let tails = [
            0x00u8, 0x41, 0x7f, 0x80, 0x8f, 0x90, 0x9f, 0xa0, 0xbf, 0xc0, 0xf5, 0xff,
        ];
        for b0 in 0x80..=0xffu8 {
            for &b1 in &tails {
                for &b2 in &tails {
                    for &b3 in &tails {
                        let s = [b0, b1, b2, b3];
                        assert_eq!(decode_utf8(&s), oracle(&s), "{s:02x?}");
                        // Cut off by the end of the input.
                        for n in 1..4 {
                            assert_eq!(decode_utf8(&s[..n]), oracle(&s[..n]), "{:02x?}", &s[..n]);
                        }
                    }
                }
            }
        }
    }
}
