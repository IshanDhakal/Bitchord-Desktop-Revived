#import <AVFoundation/AVFoundation.h>

// Called on the transport thread, never on the realtime mixer callback.
void *bc_atmos_open(const char *path) {
    @autoreleasepool {
        NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
        AVURLAsset *asset = [AVURLAsset URLAssetWithURL:url options:@{
            AVURLAssetReferenceRestrictionsKey: @(AVAssetReferenceRestrictionForbidAll)
        }];
        AVPlayerItem *item = [AVPlayerItem playerItemWithAsset:asset];
        // macOS 11 is the app's minimum deployment target (Info.plist).
        if ([item respondsToSelector:@selector(setAllowedAudioSpatializationFormats:)]) {
            item.allowedAudioSpatializationFormats = AVAudioSpatializationFormatMultichannel;
        }
        AVPlayer *player = [AVPlayer playerWithPlayerItem:item];
        player.volume = 0;
        player.allowsExternalPlayback = NO;
        return (__bridge_retained void *)player;
    }
}

// -2: failed, -1: preparing. No media URLs or NSError contents cross the bridge.
int64_t bc_atmos_clock(void *ptr, bool *playing) {
    @autoreleasepool {
        AVPlayer *player = (__bridge AVPlayer *)ptr;
        if (player.status == AVPlayerStatusFailed || player.currentItem.status == AVPlayerItemStatusFailed) return -2;
        if (player.currentItem.status != AVPlayerItemStatusReadyToPlay) return -1;
        *playing = player.timeControlStatus == AVPlayerTimeControlStatusPlaying;
        CMTime t = player.currentTime;
        return CMTIME_IS_NUMERIC(t) ? MAX(0, CMTimeConvertScale(t, 1000, kCMTimeRoundingMethod_Default).value) : -1;
    }
}

void bc_atmos_control(void *ptr, int64_t seek, bool run, float volume) {
    @autoreleasepool {
        AVPlayer *player = (__bridge AVPlayer *)ptr;
        if (player.volume != volume) player.volume = volume;
        if (seek >= 0) {
            [player seekToTime:CMTimeMake(seek, 1000) toleranceBefore:kCMTimeZero toleranceAfter:kCMTimeZero];
        }
        if (run && player.rate == 0) [player playImmediatelyAtRate:1.0];
        if (!run && player.rate != 0) [player pause];
    }
}

void bc_atmos_close(void *ptr) {
    @autoreleasepool {
        AVPlayer *player = (__bridge_transfer AVPlayer *)ptr;
        player.volume = 0;
        [player pause];
        [player replaceCurrentItemWithPlayerItem:nil];
    }
}
