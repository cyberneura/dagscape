//! Builds the GitHub web URL (https://host/owner/repo) from a remote URL.

/// None for hosts that are not GitHub and for paths not in the owner/repo form.
pub fn web_url(remote_url: &str) -> Option<String> {
    let (host, path, ssh) = split_host_path(remote_url.trim())?;
    let host = normalize_host(host, ssh)?;
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return None;
    }
    Some(format!("https://{host}/{owner}/{repo}"))
}

/// Accepts both `scheme://[user@]host[:port]/path` and the scp-like `[user@]host:path`.
/// The third value tells whether the URL connects over ssh (so the host may be an alias in
/// ~/.ssh/config)
fn split_host_path(url: &str) -> Option<(&str, &str, bool)> {
    if let Some((scheme, rest)) = url.split_once("://") {
        if !matches!(scheme, "https" | "http" | "ssh" | "git" | "git+ssh" | "ssh+git") {
            return None;
        }
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        // An ssh port has nothing to do with the web. An http(s) port is kept: GitHub Enterprise
        // serves the web on it too
        let host = match scheme {
            "https" | "http" => host,
            _ => host.split_once(':').map_or(host, |(h, _)| h),
        };
        return Some((host, path, matches!(scheme, "ssh" | "git+ssh" | "ssh+git")));
    }
    let (authority, path) = url.split_once(':')?;
    // Skip Windows drive letters (C:\...) and local paths
    if authority.len() < 2 || authority.contains('/') || authority.contains('\\') {
        return None;
    }
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    Some((host, path, true))
}

/// Over ssh, aliases such as `github.com-work` / `github-work`, used in ~/.ssh/config to switch
/// between several accounts, count as github.com. A name starting with `github-` that contains a
/// dot is a real host (GitHub Enterprise). Any other host containing "github" is also taken as
/// GitHub Enterprise and used as is.
fn normalize_host(host: &str, ssh: bool) -> Option<String> {
    let host = host.to_ascii_lowercase();
    let alias = ssh && (host.starts_with("github.com-") || (host.starts_with("github-") && !host.contains('.')));
    if host == "github.com" || host == "ssh.github.com" || alias {
        return Some("github.com".to_string());
    }
    host.contains("github").then_some(host)
}

#[cfg(test)]
mod tests {
    use super::web_url;

    #[test]
    fn accepts_the_usual_remote_forms() {
        let expected = Some("https://github.com/cyberneura/dagscape".to_string());
        for url in [
            "https://github.com/cyberneura/dagscape.git",
            "https://github.com/cyberneura/dagscape",
            "https://github.com/cyberneura/dagscape/",
            "https://user:token@github.com/cyberneura/dagscape.git",
            "git@github.com:cyberneura/dagscape.git",
            "github.com:cyberneura/dagscape",
            "ssh://git@github.com/cyberneura/dagscape.git",
            "ssh://git@ssh.github.com:443/cyberneura/dagscape.git",
            "git://github.com/cyberneura/dagscape.git",
            "git@github.com-work:cyberneura/dagscape.git",
            "git@github-work:cyberneura/dagscape.git",
        ] {
            assert_eq!(web_url(url), expected, "{url}");
        }
    }

    #[test]
    fn keeps_a_github_enterprise_host() {
        for (url, expected) in [
            ("git@github.example.com:team/app.git", "https://github.example.com/team/app"),
            ("https://github-ent.example.com/team/app.git", "https://github-ent.example.com/team/app"),
            ("https://github.example.com:8443/team/app.git", "https://github.example.com:8443/team/app"),
            ("ssh://git@github.example.com:2222/team/app.git", "https://github.example.com/team/app"),
            ("https://github.com-work.example.com/team/app.git", "https://github.com-work.example.com/team/app"),
        ] {
            assert_eq!(web_url(url).as_deref(), Some(expected), "{url}");
        }
    }

    #[test]
    fn rejects_other_hosts_and_local_paths() {
        for url in [
            "https://gitlab.com/group/project.git",
            "git@bitbucket.org:team/repo.git",
            "/srv/git/repo.git",
            "../repo",
            "C:\\repos\\app",
            "file:///srv/git/github/repo.git",
            "https://github.com/only-owner",
            "https://github.com/a/b/c",
        ] {
            assert_eq!(web_url(url), None, "{url}");
        }
    }
}
