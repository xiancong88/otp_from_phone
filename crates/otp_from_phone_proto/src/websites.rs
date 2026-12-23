//! Which websites a service signs in on, from a list built into the app (websites.tsv).
//!
//! It answers "is this really GitHub's site?" without asking the user, who can't tell while a
//! phishing site is fooling them: `github.com` is on the list, `githud.com` never is. So an account
//! may be linked to a site it lists for that account's service without the address being typed.

use crate::totp::registrable_domain;

const LIST: &str = include_str!("websites.tsv");

/// A service's name reduced to what identifies it: "GitHub", "Slack (Acme Inc)" -> "github", "slack".
fn key(name: &str) -> String {
    let mut depth = 0;
    let outside_brackets = name.chars().filter(|c| {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => {
                depth -= 1;
                return false;
            }
            _ => {}
        }
        depth == 0
    });
    outside_brackets.flat_map(char::to_lowercase).filter(|c| c.is_alphanumeric()).collect()
}

/// The registrable domains the service `issuer` uses, its main one first. Empty if it isn't known.
///
/// `issuer` is what the site called itself in the QR code the user set the account up with. Some use
/// their address (a company's own GitLab: "gitlab.example.com"); that is taken at its word.
pub fn websites_for(issuer: &str) -> Vec<String> {
    let wanted = key(issuer);
    let listed = LIST
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .find(|(name, _)| !wanted.is_empty() && *name == wanted)
        .map(|(_, domains)| domains.split(' ').filter_map(|d| registrable_domain(&format!("https://{d}"))));
    let mut sites = Vec::new();
    for site in listed.into_iter().flatten().chain(own_address(issuer)) {
        if !sites.contains(&site) {
            sites.push(site);
        }
    }
    sites
}

fn own_address(issuer: &str) -> Option<String> {
    let host = issuer.trim().to_lowercase();
    let is_host = host.contains('.') && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    // A real ending (".com"), so "node.js" isn't taken for an address.
    let real = is_host && psl::suffix(host.as_bytes()).is_some_and(|s| s.is_known());
    real.then(|| registrable_domain(&format!("https://{host}"))).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn main_site(issuer: &str) -> Option<String> {
        websites_for(issuer).into_iter().next()
    }

    #[test]
    fn services_by_the_names_they_use() {
        for (issuer, site) in [
            ("GitHub", "github.com"),
            ("github", "github.com"),
            (" Discord ", "discord.com"),
            ("Slack (Acme Inc)", "slack.com"),
            ("WordPress.com", "wordpress.com"),
            ("Amazon Web Services", "amazon.com"),
            ("Google", "google.com"),
            ("Microsoft", "live.com"),
            ("Twitter", "x.com"),
            ("X", "x.com"),
            ("npm", "npmjs.com"),
        ] {
            assert_eq!(main_site(issuer).as_deref(), Some(site), "{issuer}");
        }
        // Services that sign in on several domains.
        assert!(websites_for("Microsoft").contains(&"microsoftonline.com".into()));
        assert!(websites_for("Amazon").contains(&"amazon.co.uk".into()));
    }

    #[test]
    fn unknown_names_get_no_suggestion() {
        for issuer in ["", "()", "Githud", "My GitHub", "alice@example.com", "node.js", "v1.2", "John B. Smith", "1.2.3.4", "co.uk"] {
            assert_eq!(websites_for(issuer), Vec::<String>::new(), "{issuer}");
        }
    }

    #[test]
    fn an_address_as_the_name() {
        assert_eq!(websites_for("gitlab.example.com"), ["example.com"]);
        assert_eq!(websites_for("GitHub.com"), ["github.com"]);
    }

    /// The list is generated: check that every line can be found and used.
    #[test]
    fn every_line_is_usable() {
        let (mut names, mut unusable) = (std::collections::HashSet::new(), Vec::new());
        for line in LIST.lines().filter(|l| !l.starts_with('#')) {
            let (name, domains) = line.split_once('\t').unwrap_or_else(|| panic!("{line:?}"));
            assert_eq!(key(name), name, "looked up by its own name");
            assert!(names.insert(name), "{name} is listed twice");
            unusable.extend(domains.split(' ').filter(|d| registrable_domain(&format!("https://{d}")).is_none()));
        }
        assert!(names.len() > 1000);
        // Domains whose subdomains belong to their users (public suffixes): no account can be linked
        // to those themselves, so nothing is suggested. Anything else here is a mistake in the list.
        assert!(unusable.iter().all(|d| psl::suffix_str(d) == Some(d)), "{unusable:?}");
        assert!(unusable.len() < 20, "{unusable:?}");
    }
}
