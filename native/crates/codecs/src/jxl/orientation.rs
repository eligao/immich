use std::ops::Range;

use jxl::api::{JxlSignature, check_signature};

const BOX_HEADER: usize = 8;
const LARGE_BOX_HEADER: usize = 16;
const PARTIAL_INDEX: usize = 4;

/// Sets the EXIF `orientation` of an upright image without re-encoding it. Returns `None` if the
/// image is already oriented or its header is one this does not parse.
pub fn set_orientation(input: &[u8], orientation: i32) -> Option<Vec<u8>> {
    if !(1..=8).contains(&orientation) {
        return None;
    }
    let field = u32::try_from(orientation - 1).ok()?;
    match check_signature(input) {
        JxlSignature::Codestream => {
            let header = Header::reoriented(input, field)?;
            Some(header.splice(input, 0))
        }
        JxlSignature::Container => reorient_container(input, field),
        _ => None,
    }
}

fn reorient_container(input: &[u8], field: u32) -> Option<Vec<u8>> {
    let boxes = Boxes { input, start: 0 }.collect::<Option<Vec<_>>>()?;
    // A frame index holds offsets into the codestream, which move when the header grows.
    if boxes.iter().any(|b| b.kind == *b"jxli") {
        return None;
    }
    let (first, codestream) = boxes.iter().find_map(|b| match &b.kind {
        b"jxlc" => Some((b, b.content.clone())),
        b"jxlp" => Some((b, b.content.start + PARTIAL_INDEX..b.content.end)),
        _ => None,
    })?;
    let header = Header::reoriented(input.get(codestream.clone())?, field)?;
    let growth = header.bytes.len() - header.replaced;
    let mut output = header.splice(input, codestream.start);
    first.grow(&mut output, growth)?;
    Some(output)
}

struct IsoBox {
    kind: [u8; 4],
    start: usize,
    content: Range<usize>,
}

impl IsoBox {
    fn grow(&self, output: &mut [u8], growth: usize) -> Option<()> {
        let size = self.content.end - self.start + growth;
        let short = output.get_mut(self.start..self.start + 4)?;
        match u32::from_be_bytes(short.try_into().ok()?) {
            0 => {}
            1 => output
                .get_mut(self.start + BOX_HEADER..self.start + LARGE_BOX_HEADER)?
                .copy_from_slice(&(size as u64).to_be_bytes()),
            _ => short.copy_from_slice(&u32::try_from(size).ok()?.to_be_bytes()),
        }
        Some(())
    }
}

struct Boxes<'a> {
    input: &'a [u8],
    start: usize,
}

impl Boxes<'_> {
    fn read(&self) -> Option<IsoBox> {
        let rest = &self.input[self.start..];
        let (size, rest) = rest.split_first_chunk()?;
        let (&kind, rest) = rest.split_first_chunk()?;
        let (header, size) = match u32::from_be_bytes(*size) {
            0 => (BOX_HEADER, self.input.len() - self.start),
            1 => (
                LARGE_BOX_HEADER,
                u64::from_be_bytes(*rest.first_chunk()?).try_into().ok()?,
            ),
            size => (BOX_HEADER, size as usize),
        };
        let end = self.start.checked_add(size)?;
        (size >= header && end <= self.input.len()).then_some(IsoBox {
            kind,
            start: self.start,
            content: self.start + header..end,
        })
    }
}

impl Iterator for Boxes<'_> {
    type Item = Option<IsoBox>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.start >= self.input.len() {
            return None;
        }
        let read = self.read();
        self.start = read.as_ref().map_or(self.input.len(), |b| b.content.end);
        Some(read)
    }
}

/// The start of a codestream, up to where the byte-aligned frames or an ICC profile follow.
struct Header {
    bytes: Vec<u8>,
    /// How many bytes of the original codestream `bytes` stands for.
    replaced: usize,
}

impl Header {
    fn reoriented(codestream: &[u8], field: u32) -> Option<Self> {
        let mut reader = BitReader::new(codestream);
        reader.skip(16)?;
        skip_size(&mut reader)?;

        let metadata = reader.position;
        let all_default = reader.flag()?;
        if !all_default && reader.flag()? {
            return Self::overwrite(reader, field);
        }

        let mut writer = BitWriter::default();
        writer.copy(codestream, 0..metadata);
        writer.write(0, 1); // all_default
        writer.write(1, 1); // extra_fields
        writer.write(field, 3);
        writer.write(0, 3); // have_intrinsic_size, have_preview, have_animation
        if all_default {
            writer.write(0, 3); // 8-bit integer samples
            writer.write(1, 1); // modular_16bit_buffers
            writer.write(0, 2); // no extra channels
            writer.write(1, 1); // xyb_encoded
            writer.write(1, 1); // default colour encoding
            writer.write(1, 1); // default tone mapping
            writer.write(0, 2); // no extensions
        } else {
            let samples = reader.position;
            skip_samples_and_colour(&mut reader)?;
            writer.copy(codestream, samples..reader.position);
            writer.write(1, 1); // default tone mapping, only present with extra_fields
            let no_extensions = reader.read(2)? == 0;
            if !no_extensions {
                return None;
            }
            writer.write(0, 2);
        }
        let default_transform = reader.flag()?;
        if !default_transform {
            return None;
        }
        writer.write(1, 1);
        Some(Self {
            bytes: writer.bytes,
            replaced: reader.position.div_ceil(8),
        })
    }

    fn overwrite(mut reader: BitReader<'_>, field: u32) -> Option<Self> {
        let position = reader.position;
        let is_upright = reader.read(3)? == 0;
        if !is_upright {
            return None;
        }
        let replaced = reader.position.div_ceil(8);
        let mut writer = BitWriter::default();
        writer.copy(reader.data, 0..position);
        writer.write(field, 3);
        writer.copy(reader.data, reader.position..replaced * 8);
        Some(Self {
            bytes: writer.bytes,
            replaced,
        })
    }

    fn splice(&self, input: &[u8], start: usize) -> Vec<u8> {
        [
            &input[..start],
            &self.bytes,
            &input[start + self.replaced..],
        ]
        .concat()
    }
}

fn skip_size(reader: &mut BitReader<'_>) -> Option<()> {
    let is_small = reader.flag()?;
    let skip_side = |reader: &mut BitReader<'_>| {
        if is_small {
            reader.skip(5)
        } else {
            let bits = [9, 13, 18, 30][reader.read(2)? as usize];
            reader.skip(bits)
        }
    };
    skip_side(reader)?;
    let has_width = reader.read(3)? == 0;
    if has_width {
        skip_side(reader)?;
    }
    Some(())
}

fn skip_samples_and_colour(reader: &mut BitReader<'_>) -> Option<()> {
    let is_float = reader.flag()?;
    if is_float {
        return None;
    }
    let bit_depth_bits = [0, 0, 0, 6][reader.read(2)? as usize];
    reader.skip(bit_depth_bits)?;
    reader.skip(1)?; // modular_16bit_buffers
    let has_extra_channels = reader.read(2)? != 0;
    if has_extra_channels {
        return None;
    }
    reader.skip(1)?; // xyb_encoded
    skip_colour(reader)
}

fn skip_colour(reader: &mut BitReader<'_>) -> Option<()> {
    const RGB: u32 = 0;
    const GRAY: u32 = 1;
    const CUSTOM: u32 = 2;

    let is_default = reader.flag()?;
    if is_default {
        return Some(());
    }
    // The profile ends at a bit position that only decoding it reveals.
    let has_icc = reader.flag()?;
    if has_icc {
        return None;
    }
    let space = reader.read_enum()?;
    if !matches!(space, RGB | GRAY) {
        return None;
    }
    let white_point = reader.read_enum()?;
    if white_point == CUSTOM {
        return None;
    }
    if space == RGB {
        let primaries = reader.read_enum()?;
        if primaries == CUSTOM {
            return None;
        }
    }
    let has_gamma = reader.flag()?;
    if has_gamma {
        reader.skip(24)?;
    } else {
        reader.read_enum()?; // transfer function
    }
    reader.read_enum()?; // rendering intent
    Some(())
}

/// Reads the least significant bit of each byte first.
struct BitReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn flag(&mut self) -> Option<bool> {
        let byte = self.data.get(self.position / 8)?;
        let bit = byte >> (self.position % 8) & 1;
        self.position += 1;
        Some(bit == 1)
    }

    fn read(&mut self, bits: u32) -> Option<u32> {
        (0..bits).try_fold(0, |value, i| Some(value | u32::from(self.flag()?) << i))
    }

    fn skip(&mut self, bits: u32) -> Option<()> {
        self.read(bits).map(|_| ())
    }

    fn read_enum(&mut self) -> Option<u32> {
        match self.read(2)? {
            2 => Some(2 + self.read(4)?),
            3 => Some(18 + self.read(6)?),
            value => Some(value),
        }
    }
}

/// Pads the last byte with zeros, which is also how a codestream pads its header.
#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    position: usize,
}

impl BitWriter {
    fn write(&mut self, value: u32, bits: u32) {
        for i in 0..bits {
            if self.position.is_multiple_of(8) {
                self.bytes.push(0);
            }
            let bit = (value >> i & 1) as u8;
            self.bytes[self.position / 8] |= bit << (self.position % 8);
            self.position += 1;
        }
    }

    fn copy(&mut self, data: &[u8], bits: Range<usize>) {
        for i in bits {
            self.write(u32::from(data[i / 8] >> (i % 8) & 1), 1);
        }
    }
}
