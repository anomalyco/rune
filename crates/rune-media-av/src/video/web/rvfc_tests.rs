use super::state::{
    FrameSample, FrameUploadTracker, HAVE_CURRENT_DATA, should_cancel_rvfc_on_pause,
};

#[test]
fn pause_keeps_one_shot_rvfc_until_initial_frame_or_seek_lands() {
    // Still waiting for the initial frame: keep the pre-src callback armed.
    assert!(!should_cancel_rvfc_on_pause(false, false));
    assert!(!should_cancel_rvfc_on_pause(false, true));
    // Paused while a seek is in flight: keep the seek callback armed.
    assert!(!should_cancel_rvfc_on_pause(true, true));
    // Steady playback paused with a frame already uploaded and no seek: cancel rVFC.
    assert!(should_cancel_rvfc_on_pause(true, false));
}

#[test]
fn paused_rvfc_after_loadeddata_triggers_retry_upload_then_stays_idle() {
    let mut tracker = FrameUploadTracker::new(true);
    assert!(!tracker.has_uploaded());

    // Early `loadeddata` pushes frame 1 before `requestVideoFrameCallback` fires.
    let loadeddata = FrameSample {
        ready_state: HAVE_CURRENT_DATA,
        width: 320,
        height: 180,
        rvfc_token: 0,
        rvfc_media_time: None,
        event_token: 1,
        current_time: 0.0,
    };
    assert_eq!(tracker.should_upload(loadeddata), Some(0.0));
    tracker.mark_uploaded(0, 1, 0.0);
    assert!(tracker.has_uploaded());
    assert_eq!(tracker.should_upload(loadeddata), None);

    // When the one-shot pre-`src` rVFC callback lands, it triggers a fresh upload attempt (so an
    // earlier failed copy before the back resource was ready recovers), then stays idle while paused.
    let rvfc_landed = FrameSample {
        rvfc_token: 1,
        rvfc_media_time: Some(0.0),
        ..loadeddata
    };
    assert_eq!(tracker.should_upload(rvfc_landed), Some(0.0));
    tracker.mark_uploaded(1, 1, 0.0);
    assert_eq!(tracker.should_upload(rvfc_landed), None);
}
