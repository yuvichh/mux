//! What a password is turned into.

use aes::Aes256;
use aes::cipher::KeyInit;
use crypto_secretbox::XSalsa20Poly1305;
use model::place::Failure;
use std::fmt;
use zeroize::Zeroizing;

/// The salt rclone uses when no second password is given.
const DEFAULT_SALT: [u8; 16] = [
    0xa8, 0x0d, 0xf4, 0x3a, 0x8f, 0xbd, 0x03, 0x08, 0xa7, 0xca, 0xb8, 0x3e, 0x58, 0x1f, 0x86, 0xb1,
];

/// The bytes made of a password: a key for what files hold, a key for what
/// they are called, and the tweak that goes with the second.
const MADE: usize = 32 + 32 + 16;

/// The keys of an encrypted place.
#[derive(Clone)]
pub struct Keys {
    pub(crate) bytes: XSalsa20Poly1305,
    pub(crate) names: Aes256,
    pub(crate) tweak: [u8; 16],
}

/// Says nothing of the keys.
impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Keys")
    }
}

impl Keys {
    /// The keys for `password` and `salt`, which is what rclone calls the
    /// second password, and may be empty. This is made to be slow, so that
    /// passwords cannot be tried quickly: it takes about 50 ms.
    ///
    /// # Errors
    ///
    /// Refuses an empty password. For rclone it means keys that are all
    /// zeros, which protect nothing.
    pub fn from_password(password: &str, salt: &str) -> Result<Self, Failure> {
        if password.is_empty() {
            return Err(Failure::Fatal("An empty password protects nothing.".into()));
        }
        let salt = if salt.is_empty() {
            &DEFAULT_SALT[..]
        } else {
            salt.as_bytes()
        };
        let mut made = Zeroizing::new([0; MADE]);
        let failed = |why: &dyn fmt::Display| {
            Failure::Fatal(format!("No key could be made of the password: {why}"))
        };
        // The length here is one for hashes that are stored. How much is
        // made is as much as there is room for.
        let length = scrypt::Params::RECOMMENDED_LEN;
        let cost = scrypt::Params::new(14, 8, 1, length).map_err(|why| failed(&why))?;
        scrypt::scrypt(password.as_bytes(), salt, &cost, &mut made[..])
            .map_err(|why| failed(&why))?;
        Ok(Self::from_bytes(&made))
    }

    fn from_bytes(made: &[u8; MADE]) -> Self {
        let part = |from: usize| -> [u8; 32] { std::array::from_fn(|i| made[from + i]) };
        let (bytes, names) = (Zeroizing::new(part(0)), Zeroizing::new(part(32)));
        Self {
            bytes: XSalsa20Poly1305::new((&*bytes).into()),
            names: Aes256::new((&*names).into()),
            tweak: std::array::from_fn(|i| made[64 + i]),
        }
    }

    /// The keys rclone has without a password, which its tests use.
    #[cfg(test)]
    pub(crate) fn zero() -> Self {
        Self::from_bytes(&[0; MADE])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Kind;

    /// The names and the tweak a password gives, through a name that is
    /// encrypted with them, and the key for bytes through a block. The keys
    /// are those of `TestKey` of rclone.
    #[test]
    fn a_password_gives_the_keys_rclone_makes_of_it() {
        for (password, salt, made) in [
            (
                "potato",
                "",
                "7455c71ab17c865b8471f47b79acb07eb31d5678b80c7e2eaf4fc8066a9ee468\
                 765da27ab15d77f95796711f7b93ad63bbb484072e7180a8d17a9bbec14270d0\
                 c18d5932f55b2828c5e1e87215520310",
            ),
            (
                "potato",
                "sausage",
                "8e9b6b99f8690467a071f9cb92d0aa787f8ff178bec96f999fd5206e644a1b50\
                 3ea95ef681782dc9d9955d225bfd442c6f5d6897b029015c6f462e2a9dae2ce3\
                 f17fd7141d65274f363fc2a04dd2148a",
            ),
        ] {
            let bytes: [u8; MADE] = data_encoding::HEXLOWER
                .decode(made.as_bytes())
                .unwrap()
                .try_into()
                .unwrap();
            let ours = Keys::from_password(password, salt).unwrap();
            let rclones = Keys::from_bytes(&bytes);
            assert_eq!(ours.tweak, rclones.tweak);
            assert_eq!(
                ours.seal_name("beach.jpg", Kind::File),
                rclones.seal_name("beach.jpg", Kind::File)
            );
            assert_eq!(
                crate::blocks::seal(&ours, [1; 24], 0, b"sand").unwrap(),
                crate::blocks::seal(&rclones, [1; 24], 0, b"sand").unwrap()
            );
        }
    }

    #[test]
    fn an_empty_password_is_refused_and_keys_are_not_printed() {
        assert!(Keys::from_password("", "sausage").is_err());
        assert_eq!(format!("{:?}", Keys::zero()), "Keys");
    }
}
