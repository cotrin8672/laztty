use laztty_wire::frame::{WireImageKey, WireImageMetaCache, WireImageSent};

#[test]
fn external_callers_can_confirm_a_sent_image_by_key() {
    let key = WireImageKey {
        id: 7,
        generation: 2,
        width: 2,
        height: 3,
        bytes: 24,
    };
    let mut cache = WireImageMetaCache::default();
    cache.touch_or_confirm(&[WireImageSent { key, cached: false }]);

    assert!(cache.contains(7, 2, 2, 3, 24));
    assert!(!cache.contains(7, 3, 2, 3, 24));
}
