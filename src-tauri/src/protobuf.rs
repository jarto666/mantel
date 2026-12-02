//! Just enough Protocol Buffers for Steam's service calls: Mantel writes a few scalar fields
//! and reads back the ones it uses, skipping everything else.

/// A message being written, field by field.
#[derive(Default)]
pub struct Writer(Vec<u8>);

impl Writer {
    fn varint(&mut self, mut v: u64) {
        while v > 0x7f {
            self.0.push((v as u8 & 0x7f) | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }

    pub fn uint(mut self, field: u32, v: u64) -> Self {
        self.varint(u64::from(field) << 3);
        self.varint(v);
        self
    }

    pub fn bool(self, field: u32, v: bool) -> Self {
        self.uint(field, u64::from(v))
    }

    pub fn string(mut self, field: u32, v: &str) -> Self {
        self.varint(u64::from(field) << 3 | 2);
        self.varint(v.len() as u64);
        self.0.extend_from_slice(v.as_bytes());
        self
    }

    pub fn bytes(self) -> Vec<u8> {
        self.0
    }
}

/// One field of a message as it was sent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
}

/// The fields of a message, in order. Stops at the first malformed byte.
pub fn fields(mut buf: &[u8]) -> impl Iterator<Item = (u32, Value<'_>)> {
    std::iter::from_fn(move || {
        let key = read_varint(&mut buf)?;
        let value = match key & 7 {
            0 => Value::Varint(read_varint(&mut buf)?),
            1 => Value::Fixed64(u64::from_le_bytes(take(&mut buf, 8)?.try_into().ok()?)),
            2 => {
                let len = usize::try_from(read_varint(&mut buf)?).ok()?;
                Value::Bytes(take(&mut buf, len)?)
            }
            5 => Value::Fixed32(u32::from_le_bytes(take(&mut buf, 4)?.try_into().ok()?)),
            _ => return None,
        };
        Some(((key >> 3) as u32, value))
    })
}

fn read_varint(buf: &mut &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let (&b, rest) = buf.split_first()?;
        *buf = rest;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

fn take<'a>(buf: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    if buf.len() < n {
        return None;
    }
    let (head, rest) = buf.split_at(n);
    *buf = rest;
    Some(head)
}

impl<'a> Value<'a> {
    pub fn uint(self) -> u64 {
        match self {
            Value::Varint(v) | Value::Fixed64(v) => v,
            Value::Fixed32(v) => u64::from(v),
            Value::Bytes(_) => 0,
        }
    }

    pub fn bytes(self) -> &'a [u8] {
        match self {
            Value::Bytes(b) => b,
            _ => &[],
        }
    }

    pub fn string(self) -> String {
        String::from_utf8_lossy(self.bytes()).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_what_steam_expects() {
        // A SteamID as a varint, a bool, a string.
        let b = Writer::default().uint(1, 76561198000000000).bool(2, true).string(7, "english").bytes();
        assert_eq!(b[..10], [8, 128, 152, 249, 146, 144, 128, 128, 136, 1]);
        assert_eq!(b[10..], [16, 1, 58, 7, b'e', b'n', b'g', b'l', b'i', b's', b'h']);
    }

    #[test]
    fn reads_nested_messages_and_skips_the_rest() {
        let game = Writer::default().uint(1, 400).string(2, "Portal").uint(4, 22).bytes();
        let mut msg = Writer::default().uint(1, 1).bytes();
        msg.extend([2 << 3 | 2, game.len() as u8]);
        msg.extend(&game);
        msg.extend([9 << 3 | 5, 0, 0, 128, 63]); // a float to skip
        let top: Vec<_> = fields(&msg).collect();
        assert_eq!(top.len(), 3);
        assert_eq!(top[0], (1, Value::Varint(1)));
        let inner: Vec<_> = fields(top[1].1.bytes()).collect();
        assert_eq!(inner[1].1.string(), "Portal");
        assert_eq!(inner[2], (4, Value::Varint(22)));
        assert_eq!(top[2], (9, Value::Fixed32(0x3f80_0000)));
    }

    #[test]
    fn stops_at_a_truncated_field() {
        let mut msg = Writer::default().uint(1, 5).bytes();
        msg.extend([2 << 3 | 2, 10, 1, 2]);
        assert_eq!(fields(&msg).count(), 1);
    }
}
