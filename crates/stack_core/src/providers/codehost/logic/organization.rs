//! The Azure DevOps organization, as people type or paste it.

use reqwest::Url;

const SITE: &str = "dev.azure.com";
/// Azure DevOps' own services: `vssps.dev.azure.com/northwind`.
const SITE_SUBDOMAIN: &str = ".dev.azure.com";
/// Where organizations lived before: `northwind.visualstudio.com`.
const OLD_SITE_SUFFIX: &str = ".visualstudio.com";

/// The organization `input` names: a bare name, or any address in it
/// (`https://dev.azure.com/northwind/Mobile`, `northwind.visualstudio.com`).
/// `None` when nothing usable is left.
///
/// In lowercase, so that one organization typed in two ways is one account.
/// [`crate::CodeHostProvider::current_user`] then says how Azure DevOps spells
/// it: that is the one to store as `organization`, since the paths of the
/// repositories start with it.
#[uniffi::export]
pub fn code_organization_name(input: String) -> Option<String> {
    organization_in(&input).map(|name| name.to_lowercase())
}

/// [`code_organization_name`] as it was written.
pub(crate) fn organization_in(input: &str) -> Option<String> {
    let input = input.trim().trim_matches('/');
    let address = if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{input}")
    };
    let is_address = input.contains('/') || input.to_ascii_lowercase().ends_with(OLD_SITE_SUFFIX);
    let name = if is_address {
        let url = Url::parse(&address).ok()?;
        let host = url.host_str()?;
        match host.strip_suffix(OLD_SITE_SUFFIX) {
            // The parser lowercases a host: take the name as written.
            Some(name) => {
                let end = input.to_ascii_lowercase().find(OLD_SITE_SUFFIX)?;
                input.get(end.checked_sub(name.len())?..end)?.to_string()
            }
            None if host == SITE || host.ends_with(SITE_SUBDOMAIN) => {
                url.path_segments()?.next()?.to_string()
            }
            None => return None,
        }
    } else {
        input.to_string()
    };
    let is_name = !name.is_empty()
        && !name.eq_ignore_ascii_case(SITE)
        && name.bytes().any(|byte| byte.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    is_name.then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_or_any_address_of_it_is_the_organization() {
        for (input, expected) in [
            ("northwind", "northwind"),
            ("  NorthWind \n", "NorthWind"),
            ("north-wind_2.x", "north-wind_2.x"),
            ("https://dev.azure.com/NorthWind", "NorthWind"),
            (
                "https://dev.azure.com/NorthWind/Mobile/_git/app?x=1",
                "NorthWind",
            ),
            ("dev.azure.com/northwind/", "northwind"),
            ("DEV.AZURE.COM/northwind", "northwind"),
            ("NorthWind.visualstudio.com", "NorthWind"),
            ("https://NorthWind.VisualStudio.com/Mobile", "NorthWind"),
            ("https://vssps.dev.azure.com/NorthWind/", "NorthWind"),
            ("northwind/", "northwind"),
        ] {
            assert_eq!(
                organization_in(input).as_deref(),
                Some(expected),
                "{input:?}"
            );
            assert_eq!(
                code_organization_name(input.into()),
                Some(expected.to_lowercase()),
                "{input:?}"
            );
        }
    }

    #[test]
    fn anything_else_names_none() {
        for input in [
            "",
            " / ",
            "..",
            ".",
            "dev.azure.com",
            "https://dev.azure.com/",
            "north wind",
            "northwind?x",
            "https://example.com/northwind",
            "https://dev.azure.com.example.com/northwind",
            "northwind/mobile",
            "https://dev.azure.com/north%20wind",
            "são",
        ] {
            assert_eq!(code_organization_name(input.into()), None, "{input:?}");
        }
    }
}
