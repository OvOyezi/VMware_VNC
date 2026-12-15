use anyhow::{Result, bail};

#[derive(Default, Clone)]
pub(crate) enum VncAuth {
    #[default]
    Empty,
    Key([u8; 8]),
    InvalidLatin1,
}

impl VncAuth {
    pub fn from_password(password: &str) -> Self {
        if password.is_empty() {
            return Self::Empty;
        }
        let mut key = [0u8; 8];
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
        assert!(VncAuth::from_password("").is_empty());
        assert_eq!(
            VncAuth::from_password("aé").key().unwrap(),
            &[0x86, 0x97, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            VncAuth::from_password("1234567890").key().unwrap(),
            VncAuth::from_password("12345678").key().unwrap()
        );
        let invalid = VncAuth::from_password("12345678中");
        assert!(!invalid.is_empty());
        assert!(invalid.key().is_err());
    }
}
