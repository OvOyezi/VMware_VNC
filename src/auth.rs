use anyhow::{Result, bail};
use zeroize::Zeroizing;

#[derive(Default)]
pub(crate) enum VncAuth {
    #[default]
    Empty,
    Key(Box<Zeroizing<[u8; 8]>>),
    InvalidLatin1,
}

impl VncAuth {
    pub fn from_password(password: Zeroizing<String>) -> Self {
        if password.is_empty() {
            return Self::Empty;
        }
        let mut key = Box::new(Zeroizing::new([0; 8]));
        for (i, c) in password.chars().enumerate() {
            let Ok(byte) = u8::try_from(c as u32) else {
                return Self::InvalidLatin1;
            };
            if let Some(slot) = key.get_mut(i) {
                *slot = byte.reverse_bits();
            }
        }
        Self::Key(key)
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub fn key(&self) -> Result<&[u8; 8]> {
        match self {
            Self::Key(key) => Ok(key),
            Self::Empty => bail!("VNC authentication requires a password"),
            Self::InvalidLatin1 => bail!("VNC password must be Latin-1"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vnc_keys_preserve_latin1_validation_and_the_eight_byte_wire_format() {
        let parse = |s: &str| VncAuth::from_password(Zeroizing::new(s.to_owned()));
        assert!(parse("").is_empty());
        assert_eq!(parse("aé").key().unwrap(), &[0x86, 0x97, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            parse("1234567890").key().unwrap(),
            parse("12345678").key().unwrap()
        );
        let invalid = parse("12345678中");
        assert!(!invalid.is_empty());
        assert!(invalid.key().is_err());
    }
}
