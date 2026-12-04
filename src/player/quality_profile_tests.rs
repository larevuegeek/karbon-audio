use super::*;

#[test]
fn host_detection_keeps_minimal_for_small_virtual_machines() {
    assert_eq!(QualityProfile::for_host(true, 2), QualityProfile::Minimal);
    assert_eq!(QualityProfile::for_host(true, 4), QualityProfile::Medium);
    assert_eq!(QualityProfile::for_host(false, 2), QualityProfile::Medium);
    assert_eq!(QualityProfile::for_host(false, 8), QualityProfile::High);
}

#[test]
fn medium_is_the_default_player() {
    assert_eq!(PlayerOptions::for_profile(QualityProfile::Medium), PlayerOptions::default());
}

#[test]
fn profiles_trade_quality_for_margin_and_keep_the_rest() {
    let mut options = PlayerOptions { volume: 0.5, anti_pop: false, ..PlayerOptions::default() };
    options.output.exclusive = true;
    QualityProfile::Minimal.apply(&mut options);
    assert_eq!(options.resampler_quality, ResamplerQuality::Fast);
    assert_eq!(options.buffer_seconds, 20.0);
    assert_eq!(options.output.buffer_ms, 200);
    assert!(options.output.exclusive && !options.anti_pop && options.volume == 0.5, "le reste est gardé");
    let high = PlayerOptions::for_profile(QualityProfile::High);
    assert_eq!(high.resampler_quality, ResamplerQuality::VeryHigh);
    assert!(high.buffer_seconds <= options.buffer_seconds && high.output.buffer_ms < options.output.buffer_ms);
}

#[test]
fn names_round_trip() {
    for profile in QualityProfile::ALL {
        assert_eq!(profile.name().parse::<QualityProfile>().unwrap(), profile);
    }
    assert_eq!(" Low ".parse::<QualityProfile>().unwrap(), QualityProfile::Low);
    assert_eq!("auto".parse::<QualityProfile>().unwrap_err().kind(), io::ErrorKind::InvalidInput);
}
