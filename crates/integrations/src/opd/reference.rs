//! 1Password secret references: `op://<vault>/<item>[/<section>]/<field>`,
//! each part a name or an ID.

use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Reference {
    pub vault: String,
    pub item: String,
    pub section: Option<String>,
    pub field: String,
}

impl FromStr for Reference {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || format!("{s:?} isn't an op://vault/item[/section]/field reference");
        let rest = s.strip_prefix("op://").ok_or_else(bad)?;
        if rest.contains('?') || rest.chars().any(char::is_control) {
            return Err(bad());
        }
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.iter().any(|p| p.trim().is_empty()) {
            return Err(bad());
        }
        let own = |p: &str| p.to_owned();
        match parts[..] {
            [vault, item, field] => Ok(Self {
                vault: own(vault),
                item: own(item),
                section: None,
                field: own(field),
            }),
            [vault, item, section, field] => Ok(Self {
                vault: own(vault),
                item: own(item),
                section: Some(own(section)),
                field: own(field),
            }),
            _ => Err(bad()),
        }
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "op://{}/{}/", self.vault, self.item)?;
        if let Some(s) = &self.section {
            write!(f, "{s}/")?;
        }
        f.write_str(&self.field)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_references() {
        let r: Reference = "op://Anastro – acme/Stripe test/credential"
            .parse()
            .unwrap();
        assert_eq!(r.vault, "Anastro – acme");
        assert_eq!(r.item, "Stripe test");
        assert_eq!(r.field, "credential");
        assert_eq!(r.to_string(), "op://Anastro – acme/Stripe test/credential");
        let r: Reference = "op://v/i/s/f".parse().unwrap();
        assert_eq!(r.section.as_deref(), Some("s"));
        for bad in [
            "op://v/i",
            "op://v//f",
            "https://v/i/f",
            "op://v/i/f?attr=otp",
            "op://a/b/c/d/e",
        ] {
            assert!(bad.parse::<Reference>().is_err(), "{bad}");
        }
    }
}
