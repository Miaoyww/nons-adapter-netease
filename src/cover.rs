//! Netease CDN resizing is adapter-owned; the host only names semantic sizes.
use nons_music_adapter_sdk::cover::{CoverImage, CoverReference, CoverSize, CoverVariants};
fn clean(input: &str) -> Option<url::Url> {
    if input.is_empty() {
        return None;
    }
    let mut original = url::Url::parse(input).ok()?;
    let pairs = original
        .query_pairs()
        .filter(|(key, _)| key != "param")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    original.set_query(None);
    if !pairs.is_empty() {
        original.query_pairs_mut().extend_pairs(pairs);
    }
    Some(original)
}
pub(crate) fn image(input: &str) -> CoverImage {
    let Some(original) = clean(input) else {
        return CoverImage::default();
    };
    let sized = |pixels: u16| {
        let mut url = original.clone();
        url.query_pairs_mut()
            .append_pair("param", &format!("{pixels}y{pixels}"));
        url.to_string()
    };
    CoverImage::Variants(CoverVariants {
        small: sized(128),
        normal: sized(256),
        large: sized(512),
        exlarge: sized(1024),
        original: original.to_string(),
    })
}
pub(crate) fn reference(input: &str) -> CoverImage {
    let Some(original) = clean(input) else {
        return CoverImage::default();
    };
    CoverImage::Reference(CoverReference {
        reference: original.to_string(),
    })
}
pub(crate) fn resolve(reference: &str, size: CoverSize) -> Option<String> {
    let original = clean(reference)?;
    let pixels = match size {
        CoverSize::Small => 128,
        CoverSize::Normal => 256,
        CoverSize::Large => 512,
        CoverSize::Exlarge => 1024,
        CoverSize::Original => return Some(original.to_string()),
    };
    let mut url = original;
    url.query_pairs_mut()
        .append_pair("param", &format!("{pixels}y{pixels}"));
    Some(url.to_string())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_other_parameters_and_keeps_original_unsized() {
        let image = image("https://p1.music.126.net/cover.jpg?token=public&param=512y512");
        assert_eq!(
            image.url(CoverSize::Original),
            "https://p1.music.126.net/cover.jpg?token=public"
        );
        for (size, pixels) in [
            (CoverSize::Small, 128),
            (CoverSize::Normal, 256),
            (CoverSize::Large, 512),
            (CoverSize::Exlarge, 1024),
        ] {
            assert!(image
                .url(size)
                .ends_with(&format!("&param={pixels}y{pixels}")));
        }
        assert!(image.validate_adapter().is_ok());
    }

    #[test]
    fn arbitrary_cover_hosts_and_ports_are_resized_without_an_allowlist() {
        let image = image("https://images.example:8443/cover.jpg?token=public");
        assert_eq!(
            image.url(CoverSize::Original),
            "https://images.example:8443/cover.jpg?token=public"
        );
        assert!(image
            .url(CoverSize::Large)
            .starts_with("https://images.example:8443/cover.jpg?token=public&param=512y512"));
        assert!(image.validate_adapter().is_ok());
    }

    #[test]
    fn references_resolve_to_the_same_semantic_sizes() {
        let cover_ref = reference("https://p1.music.126.net/cover.jpg?token=public&param=512y512");
        let value = cover_ref.as_reference().unwrap();
        assert_eq!(
            resolve(value, CoverSize::Original).as_deref(),
            Some("https://p1.music.126.net/cover.jpg?token=public")
        );
        assert_eq!(
            resolve(value, CoverSize::Large).as_deref(),
            Some("https://p1.music.126.net/cover.jpg?token=public&param=512y512")
        );
        assert!(cover_ref.validate_adapter().is_ok());
        assert!(reference("").as_reference().is_none());
    }
}
