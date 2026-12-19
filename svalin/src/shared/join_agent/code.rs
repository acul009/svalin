use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct SessionCode(String);

impl SessionCode {
    pub fn generate() -> Self {
        Self(format!("{:04}", rand::random_range(0..10_000)))
    }

    pub fn increment(&mut self) {
        let current = self.0.parse::<u16>().expect("session code is four digits");
        self.0 = format!("{:04}", (current + 1) % 10_000);
    }
}

impl TryFrom<String> for SessionCode {
    type Error = &'static str;

    fn try_from(code: String) -> Result<Self, Self::Error> {
        if code.len() != 4 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err("expected four digits for the session code");
        }
        Ok(Self(code))
    }
}

#[derive(Clone)]
pub struct JoinCode {
    session: SessionCode,
    confirmation: String,
}

impl JoinCode {
    pub fn generate(session: SessionCode) -> Self {
        Self {
            session,
            confirmation: svalin_pki::generate_short_code(),
        }
    }

    pub fn session(&self) -> &SessionCode {
        &self.session
    }

    pub fn into_password(self) -> Vec<u8> {
        self.confirmation.into_bytes()
    }
}

impl fmt::Display for JoinCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (first, second) = self.confirmation.split_at(4);
        write!(f, "{}-{first}-{second}", self.session.0)
    }
}

impl FromStr for JoinCode {
    type Err = anyhow::Error;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let digits = input.replace([' ', '-'], "");
        anyhow::ensure!(
            digits.len() == 12 && digits.bytes().all(|b| b.is_ascii_digit()),
            "expected twelve digits for the join code"
        );
        let (session, confirmation) = digits.split_at(4);
        Ok(Self {
            session: SessionCode(session.to_owned()),
            confirmation: confirmation.to_owned(),
        })
    }
}
