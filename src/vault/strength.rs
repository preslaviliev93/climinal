//! Master password strength (zxcvbn). The app's name and the Windows user name count as
//! known words, so "climinal2026" or "<name>123" score low.

/// zxcvbn score a master password needs (0–4).
pub const MIN_SCORE: u8 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Strength {
    /// 0 (too guessable) … 4 (very unguessable).
    pub score: u8,
    /// Why it's weak and how to improve it; empty when it's good enough.
    pub advice: String,
}

impl Strength {
    pub fn acceptable(&self) -> bool {
        self.score >= MIN_SCORE
    }

    pub fn label(&self) -> &'static str {
        match self.score {
            0 => "Very weak",
            1 => "Weak",
            2 => "Fair",
            3 => "Strong",
            _ => "Very strong",
        }
    }
}

pub fn check(password: &str) -> Strength {
    if password.is_empty() {
        return Strength {
            score: 0,
            advice: String::new(),
        };
    }
    let user = std::env::var("USERNAME").unwrap_or_default();
    let inputs = [
        "climinal",
        "terminal",
        "vault",
        "master",
        "password",
        user.as_str(),
    ];
    let inputs: Vec<&str> = inputs.into_iter().filter(|s| !s.is_empty()).collect();
    let entropy = zxcvbn::zxcvbn(password, &inputs);
    let score = u8::from(entropy.score());
    let advice = if score >= MIN_SCORE {
        String::new()
    } else {
        let mut parts = Vec::new();
        if let Some(feedback) = entropy.feedback() {
            if let Some(w) = feedback.warning() {
                parts.push(w.to_string());
            }
            parts.extend(feedback.suggestions().iter().map(ToString::to_string));
        }
        if parts.is_empty() {
            parts.push("Add more words or characters that aren't easy to guess.".to_owned());
        }
        parts.join(" ")
    };
    Strength { score, advice }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weak_passwords_are_rejected_with_advice() {
        for weak in [
            "password123",
            "climinal2026",
            "Password1!",
            "qwertyuiop",
            "aaaaaaaaaaaa",
        ] {
            let s = check(weak);
            assert!(!s.acceptable(), "{weak:?} accepted with score {}", s.score);
            assert!(!s.advice.is_empty(), "{weak:?} has no advice");
        }
    }

    #[test]
    fn strong_passwords_pass() {
        for strong in [
            "correct horse battery staple",
            "Tr4mpoline-Velvet-Quokka!",
            "vivid otter sings in moss",
        ] {
            let s = check(strong);
            assert!(
                s.acceptable(),
                "{strong:?} rejected: {} {}",
                s.score,
                s.advice
            );
            assert!(s.advice.is_empty());
        }
    }
}
