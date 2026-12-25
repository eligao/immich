#![cfg(feature = "jxl")]

use std::sync::atomic::AtomicBool;

use codecs::Options;
use codecs::color::Target;
use codecs::image::{Pixels, Samples};
use codecs::jxl::set_orientation;
use codecs::rotate::{Orientation, rotate};

const PERCEPTUAL: &[u8] = include_bytes!("fixtures/perceptual.jxl");
const JPEG: &[u8] = include_bytes!("fixtures/jpeg.jxl");

const SIGNATURE: &[u8] = b"\0\0\0\x0cJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ";

fn decode(data: &[u8]) -> Pixels<u8> {
    let options = Options {
        color_space: Target::Srgb,
        target_size: None,
        max_pixel_size: 16384,
    };
    let image = codecs::decode(data, &options, &AtomicBool::new(false)).expect("decodes");
    let Samples::U8(rgba) = image.samples else {
        panic!("not decoded to 8 bits");
    };
    rgba
}

fn assert_oriented(name: &str, upright: &[u8], oriented: &[u8], orientation: i32) {
    let (upright, oriented) = (decode(upright), decode(oriented));
    let (w, h) = (upright.width(), upright.height());
    let exif = Orientation::from(orientation);
    let mut expected = vec![[0; 4]; w * h];
    rotate(upright.pixels(), w, w, h, exif, &mut expected);
    assert_eq!(
        (oriented.width(), oriented.height()),
        exif.dimensions(w, h),
        "{name}, orientation {orientation}"
    );
    assert!(
        oriented.pixels() == expected,
        "{name}, orientation {orientation}"
    );
}

fn boxed(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
    let size = u32::try_from(content.len() + 8).unwrap().to_be_bytes();
    [&size, &kind[..], content].concat()
}

fn boxes(container: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut rest = container;
    let mut boxes = Vec::new();
    while !rest.is_empty() {
        let size = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        boxes.push((&rest[4..8], &rest[8..size]));
        rest = &rest[size..];
    }
    boxes
}

#[test]
fn orients_every_header_kind() {
    for (name, data) in [
        ("custom colour encoding", PERCEPTUAL),
        ("default colour encoding", JPEG),
    ] {
        for orientation in 1..=8 {
            let oriented = set_orientation(data, orientation).expect(name);
            assert_oriented(name, data, &oriented, orientation);
        }
    }
}

#[test]
fn orients_every_codestream_box() {
    let (start, end) = PERCEPTUAL.split_at(20);
    let partial = [
        boxed(b"jxlp", &[&[0; 4], start].concat()),
        boxed(b"jxlp", &[&[0x80, 0, 0, 1], end].concat()),
    ]
    .concat();
    for (name, codestream) in [
        ("whole codestream", boxed(b"jxlc", PERCEPTUAL)),
        ("partial boxes", partial),
    ] {
        let container = [SIGNATURE, &codestream].concat();
        let oriented = set_orientation(&container, 6).expect(name);
        assert_oriented(name, &container, &oriented, 6);
    }
}

#[test]
fn keeps_other_boxes() {
    let oriented = set_orientation(JPEG, 8).unwrap();
    let (before, after) = (boxes(JPEG), boxes(&oriented));
    assert!(before.iter().any(|(kind, _)| kind == b"jbrd"));
    assert_eq!(before.len(), after.len());
    for ((kind, content), (oriented_kind, oriented_content)) in before.into_iter().zip(after) {
        assert_eq!(kind, oriented_kind);
        if !kind.starts_with(b"jxl") {
            assert_eq!(content, oriented_content);
        }
    }
}

#[test]
fn rejects_what_it_cannot_orient() {
    let oriented = set_orientation(PERCEPTUAL, 6).unwrap();
    let codestream = boxed(b"jxlc", PERCEPTUAL);
    let index = boxed(b"jxli", &[0; 8]);
    let index_before = [SIGNATURE, &index, &codestream].concat();
    let index_after = [SIGNATURE, &codestream, &index].concat();
    for (name, data) in [
        ("already oriented", &oriented[..]),
        ("frame index before the codestream", &index_before),
        ("frame index after the codestream", &index_after),
        ("animation", include_bytes!("fixtures/animated.jxl")),
        ("ICC profile", include_bytes!("fixtures/xyb_icc.jxl")),
        ("alpha", include_bytes!("fixtures/srgb_alpha.jxl")),
        ("not JPEG XL", b"\xff\xd8\xff\xe0"),
        ("empty", b""),
    ] {
        assert!(set_orientation(data, 6).is_none(), "{name}");
    }
    for orientation in [-1, 0, 9] {
        assert!(set_orientation(PERCEPTUAL, orientation).is_none());
    }
}

#[test]
fn survives_truncation() {
    for data in [PERCEPTUAL, JPEG] {
        for end in 0..data.len() {
            set_orientation(&data[..end], 6);
        }
    }
}
