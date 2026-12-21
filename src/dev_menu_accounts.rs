use std::collections::BTreeSet;

/// Longest account key, matching the gateway's canonical account name.
const MAX_ACCOUNT_LEN: usize = 31;

/// Operator allowlist of gateway-vouched account names that may use the developer menu on a non-link realm.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DevMenuAccounts(BTreeSet<String>);

fn canonical(raw: &str) -> Result<String, String> {
    let name = raw.trim().to_ascii_lowercase();
    let valid = !name.is_empty()
        && name.len() <= MAX_ACCOUNT_LEN
        && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-'));
    if valid {
        Ok(name)
    } else {
        Err(format!("invalid dev-menu account {raw:?}: expected 1 to {MAX_ACCOUNT_LEN} characters of a-z, 0-9, '_' or '-'"))
    }
}

impl DevMenuAccounts {
    /// Splits a comma-separated list, trimming entries, skipping empty pieces and lowercasing the rest.
    pub fn parse_list(raw: &str) -> Result<Vec<String>, String> {
        raw.split(',')
            .map(str::trim)
            .filter(|piece| !piece.is_empty())
            .map(canonical)
            .collect()
    }

    /// Builds the set from entries that are validated and normalized here.
    pub fn from_canonical<I, S>(entries: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        entries
            .into_iter()
            .map(|entry| canonical(entry.as_ref()))
            .collect::<Result<BTreeSet<_>, _>>()
            .map(Self)
    }

    /// Whether the vouched `account`, compared trimmed and ASCII-lowercase, is listed.
    pub fn allows(&self, account: &str) -> bool {
        let account = account.trim().to_ascii_lowercase();
        !account.is_empty() && self.0.contains(&account)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_list_trims_lowercases_and_skips_empty_pieces() {
        assert_eq!(DevMenuAccounts::parse_list(" DevOne ").unwrap(), ["devone"]);
        assert_eq!(DevMenuAccounts::parse_list("devone").unwrap(), ["devone"]);
        assert_eq!(DevMenuAccounts::parse_list("a,,b").unwrap(), ["a", "b"]);
        assert_eq!(DevMenuAccounts::parse_list(" Acct-One , dev_two ,").unwrap(), ["acct-one", "dev_two"]);
        assert!(DevMenuAccounts::parse_list("").unwrap().is_empty());
        assert!(DevMenuAccounts::parse_list(" , ,").unwrap().is_empty());
    }

    #[test]
    fn parse_list_rejects_invalid_entries() {
        let longest = "a".repeat(MAX_ACCOUNT_LEN);
        assert_eq!(DevMenuAccounts::parse_list(&longest).unwrap(), [longest.clone()]);
        for bad in [format!("{longest}a"), "a b".to_owned(), "é".to_owned(), ";".to_owned(), "ok,bad;".to_owned(), "a.b".to_owned()] {
            assert!(DevMenuAccounts::parse_list(&bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn allows_normalizes_the_vouched_account_and_fails_closed() {
        let accounts = DevMenuAccounts::from_canonical(DevMenuAccounts::parse_list("devone,acct-one").unwrap()).unwrap();
        assert!(!accounts.is_empty());
        assert!(accounts.allows("devone"));
        assert!(accounts.allows(" DevOne "));
        assert!(accounts.allows("ACCT-ONE"));
        assert!(!accounts.allows("devtwo"));
        assert!(!accounts.allows(""));
        assert!(!accounts.allows("   "));
        let empty = DevMenuAccounts::default();
        assert!(empty.is_empty());
        assert!(!empty.allows("devone"));
        assert!(!empty.allows(""));
    }

    #[test]
    fn from_canonical_validates_every_entry() {
        assert!(DevMenuAccounts::from_canonical(["devone", "bad name"]).is_err());
        assert_eq!(
            DevMenuAccounts::from_canonical([" DevOne ", "devone"]).unwrap(),
            DevMenuAccounts::from_canonical(["devone"]).unwrap()
        );
    }
}
