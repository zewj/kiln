//! Text file encodings: what a file's bytes decode as, and the bytes a save writes back.

use std::io;

/// The encodings kiln reads and writes, as Sublime names them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Encoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Windows1252,
}

impl Encoding {
    pub const ALL: [Encoding; 5] = [
        Self::Utf8,
        Self::Utf8Bom,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::Windows1252,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 with BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Windows1252 => "Western (Windows 1252)",
        }
    }
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Decode a file: a UTF-8 or UTF-16 BOM picks the encoding, else UTF-8, else Windows 1252.
/// Errors for binary files (invalid UTF-8 holding a NUL) and broken UTF-16.
pub fn decode(bytes: Vec<u8>) -> io::Result<(String, Encoding)> {
    let enc = match bytes.as_slice() {
        [0xEF, 0xBB, 0xBF, ..] => Encoding::Utf8Bom,
        [0xFF, 0xFE, ..] => Encoding::Utf16Le,
        [0xFE, 0xFF, ..] => Encoding::Utf16Be,
        _ => match String::from_utf8(bytes) {
            Ok(text) => return Ok((text, Encoding::Utf8)),
            Err(e) if e.as_bytes().contains(&0) => {
                return Err(invalid("binary file: not valid UTF-8".into()));
            }
            Err(e) => return Ok((decode_1252(e.as_bytes()), Encoding::Windows1252)),
        },
    };
    Ok((decode_as(bytes, enc)?, enc))
}

/// Decode as `enc`, skipping its BOM if there is one. Never replaces bad bytes: errors instead.
pub fn decode_as(mut bytes: Vec<u8>, enc: Encoding) -> io::Result<String> {
    let bad = || invalid(format!("file is not valid {}", enc.name()));
    match enc {
        Encoding::Utf8 | Encoding::Utf8Bom => {
            if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
                bytes.drain(..3);
            }
            String::from_utf8(bytes).map_err(|_| bad())
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let le = enc == Encoding::Utf16Le;
            let bom: [u8; 2] = if le { [0xFF, 0xFE] } else { [0xFE, 0xFF] };
            let body = bytes.strip_prefix(&bom).unwrap_or(&bytes);
            if !body.len().is_multiple_of(2) {
                return Err(bad());
            }
            let units = body.as_chunks::<2>().0.iter().map(|&p| {
                if le {
                    u16::from_le_bytes(p)
                } else {
                    u16::from_be_bytes(p)
                }
            });
            char::decode_utf16(units)
                .collect::<Result<String, _>>()
                .map_err(|_| bad())
        }
        Encoding::Windows1252 => Ok(decode_1252(&bytes)),
    }
}

/// Bytes for `text` in `enc`, with the BOM the encoding names. Errors, writing nothing, when
/// a character has no byte in Windows 1252.
pub fn encode(text: &str, enc: Encoding) -> io::Result<Vec<u8>> {
    Ok(match enc {
        Encoding::Utf8 => text.as_bytes().to_vec(),
        Encoding::Utf8Bom => [&[0xEF, 0xBB, 0xBF], text.as_bytes()].concat(),
        Encoding::Utf16Le => [0xFF, 0xFE]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect(),
        Encoding::Utf16Be => [0xFE, 0xFF]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_be_bytes))
            .collect(),
        Encoding::Windows1252 => text
            .chars()
            .map(|c| {
                encode_1252(c).ok_or_else(|| {
                    invalid(format!("{c:?} can't be saved as Western (Windows 1252)"))
                })
            })
            .collect::<io::Result<_>>()?,
    })
}

/// Windows 1252's 0x80..=0x9F. The five unassigned bytes map to the C1 control with the same
/// number, as browsers do, so every byte decodes and encodes back unchanged.
const HIGH_1252: [char; 32] = [
    '\u{20AC}', '\u{81}', '\u{201A}', '\u{192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{2C6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8D}', '\u{17D}', '\u{8F}',
    '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{2DC}', '\u{2122}', '\u{161}', '\u{203A}', '\u{153}', '\u{9D}', '\u{17E}', '\u{178}',
];

fn decode_1252(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0x80..=0x9F => HIGH_1252[b as usize - 0x80],
            _ => b as char,
        })
        .collect()
}

fn encode_1252(c: char) -> Option<u8> {
    if let Some(i) = HIGH_1252.iter().position(|&h| h == c) {
        return Some(0x80 + i as u8);
    }
    match c as u32 {
        n @ (0..=0x7F | 0xA0..=0xFF) => Some(n as u8),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_encoding_round_trips() {
        let text = "a\u{e9}\u{20ac}\nz";
        for enc in Encoding::ALL {
            let bytes = encode(text, enc).unwrap();
            assert_eq!(
                decode(bytes.clone()).unwrap(),
                (text.into(), enc),
                "{enc:?}"
            );
            assert_eq!(decode_as(bytes, enc).unwrap(), text, "{enc:?}");
        }
    }

    #[test]
    fn boms_are_written_and_detected() {
        assert_eq!(encode("a", Encoding::Utf8Bom).unwrap(), b"\xEF\xBB\xBFa");
        assert_eq!(encode("a", Encoding::Utf16Le).unwrap(), b"\xFF\xFEa\0");
        assert_eq!(encode("a", Encoding::Utf16Be).unwrap(), b"\xFE\xFF\0a");
        assert_eq!(encode("a", Encoding::Utf8).unwrap(), b"a");
        assert_eq!(
            decode(b"\xEF\xBB\xBFhi".to_vec()).unwrap(),
            ("hi".into(), Encoding::Utf8Bom)
        );
    }

    #[test]
    fn invalid_utf8_falls_back_to_1252_losslessly() {
        let all: Vec<u8> = (1..=255).collect();
        let (text, enc) = decode(all.clone()).unwrap();
        assert_eq!(enc, Encoding::Windows1252);
        assert!(text.starts_with('\u{1}') && text.contains('\u{20ac}'));
        assert_eq!(encode(&text, enc).unwrap(), all);
        // 0x00 too, when asked for 1252 explicitly.
        let with_nul: Vec<u8> = (0..=255).collect();
        let text = decode_as(with_nul.clone(), Encoding::Windows1252).unwrap();
        assert_eq!(encode(&text, Encoding::Windows1252).unwrap(), with_nul);
    }

    #[test]
    fn binary_and_broken_files_error() {
        assert!(decode(vec![0xC3, 0x00, 0xFF]).is_err());
        assert!(decode(vec![0xFF, 0xFE, 0x00]).is_err()); // odd-length UTF-16
        assert!(decode_as(vec![0xFF], Encoding::Utf8).is_err());
        assert!(decode_as(vec![0x00, 0xD8], Encoding::Utf16Le).is_err()); // lone surrogate
    }

    #[test]
    fn unmappable_1252_char_is_an_error() {
        assert!(encode("\u{4e2d}", Encoding::Windows1252).is_err());
    }
}
