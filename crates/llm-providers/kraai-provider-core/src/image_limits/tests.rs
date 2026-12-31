use super::*;

fn config(values: &[(&str, DynamicValue)]) -> DynamicConfig {
    values
        .iter()
        .map(|(key, value)| (String::from(*key), value.clone()))
        .collect()
}

#[test]
fn encoded_images_fit_the_request_size() {
    for megabytes in [128, 512] {
        let limits = ImageLimits::within_request(1, megabytes);
        assert!(limits.bytes.div_ceil(3) * 4 < megabytes * 1_000_000);
    }
}

#[test]
fn each_configured_limit_replaces_only_its_own_default() {
    let limits = |values: &[_]| {
        ConfiguredImageLimits::from_config(&config(values))
            .unwrap()
            .or(ImageLimits {
                count: 10,
                bytes: 100,
                each: None,
            })
    };
    assert_eq!(limits(&[]).count, 10);
    let count = limits(&[(COUNT_KEY, 3.into())]);
    assert_eq!((count.count, count.bytes), (3, 100));
    let bytes = limits(&[(BYTES_KEY, 7.into())]);
    assert_eq!((bytes.count, bytes.bytes), (10, 7));
}

#[test]
fn limits_must_be_positive_integers() {
    for value in [0.into(), (-1).into(), "8".into(), DynamicValue::Bool(true)] {
        for (key, _) in KEYS {
            let config = config(&[(key, value.clone())]);
            assert_eq!(ConfiguredImageLimits::validate(&config).len(), 1);
            assert!(ConfiguredImageLimits::from_config(&config).is_err());
        }
    }
}
