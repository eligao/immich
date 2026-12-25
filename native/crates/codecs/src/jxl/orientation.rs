/// Sets the EXIF `orientation` of an upright image without re-encoding it. Returns `None` if the
/// image is already oriented or its header is one this does not parse.
pub fn set_orientation(input: &[u8], orientation: i32) -> Option<Vec<u8>> {
    let field = u128::try_from(orientation.checked_sub(1)?).ok()?;
    if field > 7 {
        return None;
    }
    if input.starts_with(b"\xff\x0a") {
        let (header, replaced) = reorient_header(input, field)?;
        return Some([&header, &input[replaced..]].concat());
    }

    let mut output = Vec::with_capacity(input.len() + 1);
    let mut is_oriented = false;
    let mut rest = input;
    while !rest.is_empty() {
        let size = u32::from_be_bytes(*rest.first_chunk()?) as usize;
        let (iso_box, next) = rest.split_at_checked(size)?;
        rest = next;
        let start = match iso_box.get(4..8)? {
            // A frame index holds offsets into the codestream, which move when the header grows.
            b"jxli" => return None,
            b"jxlc" if !is_oriented => 8,
            b"jxlp" if !is_oriented => 12, // after the index of the part
            _ => {
                output.extend(iso_box);
                continue;
            }
        };
        let (header, replaced) = reorient_header(iso_box.get(start..)?, field)?;
        let grown = u32::try_from(size + header.len() - replaced).ok()?;
        output.extend(grown.to_be_bytes());
        output.extend(&iso_box[4..start]);
        output.extend(header);
        output.extend(&iso_box[start + replaced..]);
        is_oriented = true;
    }
    is_oriented.then_some(output)
}

/// Returns the new start of the codestream and how many bytes of the old one it replaces.
fn reorient_header(codestream: &[u8], field: u128) -> Option<(Vec<u8>, usize)> {
    let mut bytes = [0; 16];
    let length = codestream.len().min(bytes.len());
    bytes[..length].copy_from_slice(&codestream[..length]);
    let mut header = Header {
        bits: u128::from_le_bytes(bytes),
        position: 16,
    };

    header.skip_size()?;
    header.expect(0, 1)?; // all_default
    let extra_fields = header.position;
    header.expect(0, 1)?;
    let samples = header.position;
    header.skip_samples()?;
    header.skip_colour()?;
    let tone_mapping = header.position;
    header.expect(0, 2)?; // extensions
    header.expect(1, 1)?; // default transform
    let end = header.position;

    let replaced = end.div_ceil(8) as usize;
    let grown = (end + 7).div_ceil(8) as usize;
    if replaced > length || grown > bytes.len() {
        return None;
    }
    // Setting extra_fields also adds three flags, left unset, and a default tone mapping.
    let reoriented = header.range(0, extra_fields)
        | 1 << extra_fields
        | field << (extra_fields + 1)
        | header.range(samples, tone_mapping) << (samples + 6)
        | 1 << (tone_mapping + 6)
        | header.range(tone_mapping, end) << (tone_mapping + 7);
    Some((reoriented.to_le_bytes()[..grown].to_vec(), replaced))
}

/// The start of a codestream. Fields are packed from the least significant bit, so it reads as one
/// integer.
struct Header {
    bits: u128,
    position: u32,
}

impl Header {
    fn range(&self, from: u32, to: u32) -> u128 {
        self.bits >> from & ((1 << (to - from)) - 1)
    }

    fn read(&mut self, count: u32) -> Option<u128> {
        let end = self.position + count;
        let value = (end < u128::BITS).then(|| self.range(self.position, end))?;
        self.position = end;
        Some(value)
    }

    fn read_enum(&mut self) -> Option<u128> {
        match self.read(2)? {
            2 => Some(2 + self.read(4)?),
            3 => Some(18 + self.read(6)?),
            value => Some(value),
        }
    }

    fn expect(&mut self, value: u128, count: u32) -> Option<()> {
        (self.read(count)? == value).then_some(())
    }

    fn skip_size(&mut self) -> Option<()> {
        let is_small = self.read(1)? == 1;
        let skip_side = |header: &mut Self| {
            let count = if is_small {
                5
            } else {
                [9, 13, 18, 30][header.read(2)? as usize]
            };
            header.read(count)
        };
        skip_side(self)?;
        let has_width = self.read(3)? == 0;
        if has_width {
            skip_side(self)?;
        }
        Some(())
    }

    fn skip_samples(&mut self) -> Option<()> {
        self.expect(0, 1)?; // float samples
        let has_custom_depth = self.read(2)? == 3;
        if has_custom_depth {
            self.read(6)?;
        }
        self.read(1)?; // modular_16bit_buffers
        self.expect(0, 2)?; // extra channels
        self.read(1)?; // xyb_encoded
        Some(())
    }

    fn skip_colour(&mut self) -> Option<()> {
        const CUSTOM: u128 = 2;

        let is_default = self.read(1)? == 1;
        if is_default {
            return Some(());
        }
        self.expect(0, 1)?; // ICC profile
        self.expect(0, 2)?; // RGB
        let (white_point, primaries) = (self.read_enum()?, self.read_enum()?);
        if white_point == CUSTOM || primaries == CUSTOM {
            return None;
        }
        let has_gamma = self.read(1)? == 1;
        if has_gamma {
            self.read(24)?;
        } else {
            self.read_enum()?; // transfer function
        }
        self.read_enum()?; // rendering intent
        Some(())
    }
}
