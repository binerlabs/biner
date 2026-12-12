use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Signed(Length),
    Unsigned(Length),
    Double,
    LongDouble,
    Object,
    CString,
    WideString,
    WideChar,
    Pointer,
}

impl Kind {
    pub fn numeric(self) -> bool {
        matches!(
            self,
            Self::Signed(_) | Self::Unsigned(_) | Self::Double | Self::LongDouble
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Length {
    Hh,
    H,
    Default,
    L,
    Ll,
    J,
    Z,
    T,
    BigL,
    Q,
}

impl Length {
    fn strip(bytes: &[u8]) -> (Self, &[u8]) {
        match bytes {
            [b'h', b'h', rest @ ..] => (Self::Hh, rest),
            [b'h', rest @ ..] => (Self::H, rest),
            [b'l', b'l', rest @ ..] => (Self::Ll, rest),
            [b'l', rest @ ..] => (Self::L, rest),
            [b'j', rest @ ..] => (Self::J, rest),
            [b'z', rest @ ..] => (Self::Z, rest),
            [b't', rest @ ..] => (Self::T, rest),
            [b'L', rest @ ..] => (Self::BigL, rest),
            [b'q', rest @ ..] => (Self::Q, rest),
            rest => (Self::Default, rest),
        }
    }
}

fn conversion(bytes: &[u8]) -> Result<(Kind, &[u8]), Error> {
    use Length::{BigL, Default, L, Ll, Q};
    let (length, bytes) = Length::strip(bytes);
    let (&specifier, tail) = bytes.split_first().ok_or(Error::Syntax)?;
    let kind = match (specifier, length) {
        (b'd' | b'i', Q) => Kind::Signed(Ll),
        (b'u' | b'o' | b'x' | b'X', Q) => Kind::Unsigned(Ll),
        (b'd' | b'i', length) if length != BigL => Kind::Signed(length),
        (b'u' | b'o' | b'x' | b'X', length) if length != BigL => Kind::Unsigned(length),
        (b'd' | b'i' | b'u' | b'o' | b'x' | b'X', _) => return Err(Error::Syntax),
        (b'a' | b'A' | b'e' | b'E' | b'f' | b'F' | b'g' | b'G', Default | L) => Kind::Double,
        (b'a' | b'A' | b'e' | b'E' | b'f' | b'F' | b'g' | b'G', BigL) => Kind::LongDouble,
        (b'@', Default) => Kind::Object,
        (b's', Default) => Kind::CString,
        (b's', L) | (b'S', Default) => Kind::WideString,
        (b'c', Default) => Kind::Signed(Default),
        (b'c', L) | (b'C', Default) => Kind::WideChar,
        (b'p', Default) => Kind::Pointer,
        _ => return Err(Error::Syntax),
    };
    Ok((kind, tail))
}

pub(super) type Signature = BTreeMap<u16, Kind>;
pub(super) type References<'a> = BTreeMap<&'a str, (u16, Kind)>;

const MAX_ARGUMENT: u16 = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Error {
    Syntax,
    Types,
    Reference,
}

#[derive(Default)]
pub(super) struct Used<'a> {
    pub arguments: Signature,
    pub numeric_values: BTreeSet<u16>,
    pub references: BTreeSet<&'a str>,
    pub bare_percent: bool,
}

pub(super) fn descriptor(index: u64, specifier: &str) -> Result<(u16, Kind), Error> {
    let index = u16::try_from(index)
        .ok()
        .filter(|n| (1..=MAX_ARGUMENT).contains(n))
        .ok_or(Error::Reference)?;
    let (kind, tail) = conversion(specifier.as_bytes()).map_err(|_| Error::Reference)?;
    if !tail.is_empty() || !kind.numeric() {
        return Err(Error::Reference);
    }
    Ok((index, kind))
}

pub(super) fn name(value: &str) -> bool {
    let mut bytes = value.bytes();
    value.len() <= 128
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn digits(bytes: &[u8]) -> (&[u8], &[u8]) {
    bytes.split_at(bytes.iter().take_while(|b| b.is_ascii_digit()).count())
}

fn position(bytes: &[u8]) -> Result<(Option<u16>, &[u8]), Error> {
    let (number, tail) = digits(bytes);
    if let [b'$', rest @ ..] = tail {
        let index = std::str::from_utf8(number)
            .ok()
            .and_then(|n| n.parse().ok())
            .filter(|n| (1..=MAX_ARGUMENT).contains(n))
            .ok_or(Error::Syntax)?;
        Ok((Some(index), rest))
    } else {
        Ok((None, bytes))
    }
}

struct Parser<'map, 'a> {
    result: Used<'a>,
    references: &'map References<'a>,
    substitution: Option<(u16, Kind)>,
    next: u16,
    positional: Option<bool>,
}

impl Parser<'_, '_> {
    fn argument(&mut self, position: Option<u16>, kind: Kind, width: bool) -> Result<u16, Error> {
        let positional = position.is_some();
        if self.positional.is_some_and(|last| last != positional) {
            return Err(Error::Syntax);
        }
        self.positional = Some(positional);
        let index = match (position, self.substitution) {
            (Some(index), _) => index,
            (None, Some((index, expected))) => {
                if width || self.next != 1 || kind != expected {
                    return Err(Error::Types);
                }
                self.next += 1;
                index
            }
            (None, None) => {
                if self.next > MAX_ARGUMENT {
                    return Err(Error::Syntax);
                }
                let index = self.next;
                self.next += 1;
                index
            }
        };
        self.assign(index, kind)?;
        Ok(index)
    }

    fn assign(&mut self, index: u16, kind: Kind) -> Result<(), Error> {
        if self
            .result
            .arguments
            .insert(index, kind)
            .is_some_and(|existing| existing != kind)
        {
            return Err(Error::Types);
        }
        Ok(())
    }

    fn width<'a>(&mut self, bytes: &'a [u8]) -> Result<&'a [u8], Error> {
        match bytes {
            [b'*', rest @ ..] => {
                let (index, rest) = position(rest)?;
                self.argument(index, Kind::Signed(Length::Default), true)?;
                Ok(rest)
            }
            _ => Ok(digits(bytes).1),
        }
    }

    fn directive<'a>(&mut self, bytes: &'a [u8]) -> Result<&'a [u8], Error> {
        if let [b'%', rest @ ..] = bytes {
            return Ok(rest);
        }
        if let [b'a', b'r', b'g', rest @ ..] = bytes
            && rest
                .first()
                .is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_')
        {
            let (index, kind) = self.substitution.ok_or(Error::Reference)?;
            self.assign(index, kind)?;
            return Ok(rest);
        }
        let (index, bytes) = position(bytes)?;
        if let [b'#', b'@', rest @ ..] = bytes {
            let end = rest
                .iter()
                .position(|b| *b == b'@')
                .ok_or(Error::Reference)?;
            let name = std::str::from_utf8(&rest[..end]).map_err(|_| Error::Reference)?;
            let (&name, &(expected, kind)) = self
                .references
                .get_key_value(name)
                .ok_or(Error::Reference)?;
            if self.substitution.is_some() || self.argument(index, kind, false)? != expected {
                return Err(Error::Reference);
            }
            self.result.references.insert(name);
            return Ok(&rest[end + 1..]);
        }
        let flags = bytes.iter().take_while(|b| b"-+ #0'".contains(b)).count();
        let mut bytes = self.width(&bytes[flags..])?;
        if let [b'.', rest @ ..] = bytes {
            bytes = self.width(rest)?;
        }
        let (kind, tail) = conversion(bytes)?;
        let index = self.argument(index, kind, false)?;
        if kind.numeric() && bytes[bytes.len() - tail.len() - 1] != b'c' {
            self.result.numeric_values.insert(index);
        }
        Ok(tail)
    }
}

pub(super) fn parse<'a>(
    value: &str,
    references: &References<'a>,
    substitution: Option<(u16, Kind)>,
) -> Result<Used<'a>, Error> {
    let mut parser = Parser {
        result: Used::default(),
        references,
        substitution,
        next: 1,
        positional: None,
    };
    let mut bytes = value.as_bytes();
    let mut formatted = false;
    while let Some(percent) = bytes.iter().position(|b| *b == b'%') {
        let next = &bytes[percent + 1..];
        // A plain catalog string can contain a terminal percent. Once acting
        // as a format string, a literal percent must be escaped.
        if next.is_empty() && !formatted && substitution.is_none() {
            parser.result.bare_percent = true;
            break;
        }
        bytes = parser.directive(next)?;
        formatted = true;
    }
    Ok(parser.result)
}

// Merging signatures is used only for source inference. A conflicting type for
// an index can never be resolved by choosing one of the variants arbitrarily.
pub(super) fn merge(into: &mut Signature, from: &Signature) -> Result<(), Error> {
    for (&index, &kind) in from {
        if into
            .insert(index, kind)
            .is_some_and(|existing| existing != kind)
        {
            return Err(Error::Types);
        }
    }
    Ok(())
}
