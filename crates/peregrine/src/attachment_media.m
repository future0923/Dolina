#import <AppKit/AppKit.h>
#import <AVFoundation/AVFoundation.h>
#import <QuartzCore/QuartzCore.h>
#import <ImageIO/ImageIO.h>

static CFDataRef encode_png(CGImageRef image, NSDictionary *options) {
    NSMutableData *bytes = [NSMutableData data];
    CGImageDestinationRef dest = CGImageDestinationCreateWithData(
        (__bridge CFMutableDataRef)bytes, CFSTR("public.png"), 1, NULL);
    if (!dest) return NULL;
    CGImageDestinationAddImage(dest, image, (__bridge CFDictionaryRef)options);
    BOOL complete = CGImageDestinationFinalize(dest);
    CFRelease(dest);
    return complete ? (__bridge_retained CFDataRef)bytes : NULL;
}

// The caller checks decoded size limits before entering ImageIO. Decode frame zero
// once, then derive the square Retina tile from the same pixels as the chat image.
CFDataRef peregrine_image_preview(const uint8_t *bytes, size_t length, size_t maxEdge,
                                   CFDataRef *tile) {
    @autoreleasepool {
        NSData *data = [NSData dataWithBytesNoCopy:(void *)bytes length:length freeWhenDone:NO];
        CGImageSourceRef source = CGImageSourceCreateWithData((__bridge CFDataRef)data, NULL);
        if (!source) return NULL;
        NSDictionary *options = @{(id)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
                                  (id)kCGImageSourceThumbnailMaxPixelSize: @(maxEdge),
                                  (id)kCGImageSourceShouldCacheImmediately: @YES};
        CGImageRef image = CGImageSourceCreateThumbnailAtIndex(source, 0, (__bridge CFDictionaryRef)options);
        BOOL complete = CGImageSourceGetStatusAtIndex(source, 0) == kCGImageStatusComplete;
        CFRelease(source);
        if (!image) return NULL;
        CFDataRef preview = complete ? encode_png(image, nil) : NULL;
        if (preview && maxEdge > 192) {
            size_t w = CGImageGetWidth(image), h = CGImageGetHeight(image), side = MIN(w, h);
            CGImageRef square = CGImageCreateWithImageInRect(image, CGRectMake((w-side)/2, (h-side)/2, side, side));
            if (square) {
                *tile = encode_png(square, @{(id)kCGImageDestinationImageMaxPixelSize: @(MIN(side, 192))});
                CGImageRelease(square);
            }
        }
        CGImageRelease(image);
        return preview;
    }
}

double peregrine_movie_poster(const char *path, const char *destination) {
    @autoreleasepool {
        AVURLAsset *asset = [AVURLAsset URLAssetWithURL:[NSURL fileURLWithPath:@(path)] options:nil];
        AVAssetImageGenerator *generator = [AVAssetImageGenerator assetImageGeneratorWithAsset:asset];
        generator.maximumSize = CGSizeMake(1280, 720);
        generator.appliesPreferredTrackTransform = YES;
        CGImageRef image = [generator copyCGImageAtTime:kCMTimeZero actualTime:NULL error:NULL];
        if (image) {
            NSBitmapImageRep *bitmap = [[NSBitmapImageRep alloc] initWithCGImage:image];
            CGImageRelease(image);
            [[bitmap representationUsingType:NSBitmapImageFileTypePNG properties:@{}] writeToFile:@(destination) atomically:YES];
        }
        return CMTimeGetSeconds(asset.duration);
    }
}

@interface PeregrineVideo : NSObject
@property(nonatomic, strong) AVPlayer *player;
@property(nonatomic, strong) AVPlayerItemVideoOutput *output;
@end
@implementation PeregrineVideo
@end

void *peregrine_movie_open(const char *path) {
    @autoreleasepool {
        PeregrineVideo *video = [[PeregrineVideo alloc] init];
        AVPlayerItem *item = [AVPlayerItem playerItemWithURL:[NSURL fileURLWithPath:@(path)]];
        video.output = [[AVPlayerItemVideoOutput alloc] initWithPixelBufferAttributes:
            @{(id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_32BGRA)}];
        [item addOutput:video.output];
        video.player = [AVPlayer playerWithPlayerItem:item];
        return (__bridge_retained void *)video;
    }
}

void peregrine_movie_close(void *handle) {
    @autoreleasepool {
        PeregrineVideo *video = (__bridge_transfer PeregrineVideo *)handle;
        [video.player pause];
    }
}

void peregrine_movie_play(void *handle, bool play) {
    PeregrineVideo *video = (__bridge PeregrineVideo *)handle;
    if (play) [video.player play]; else [video.player pause];
}

void peregrine_movie_seek(void *handle, double seconds) {
    PeregrineVideo *video = (__bridge PeregrineVideo *)handle;
    [video.player seekToTime:CMTimeMakeWithSeconds(seconds, 600)
        toleranceBefore:kCMTimeZero toleranceAfter:kCMTimeZero];
}

double peregrine_movie_position(void *handle) {
    PeregrineVideo *video = (__bridge PeregrineVideo *)handle;
    return CMTimeGetSeconds(video.player.currentTime);
}

uint8_t *peregrine_movie_frame(void *handle, uint32_t *width, uint32_t *height) {
    @autoreleasepool {
        PeregrineVideo *video = (__bridge PeregrineVideo *)handle;
        CMTime time = [video.output itemTimeForHostTime:CACurrentMediaTime()];
        if (![video.output hasNewPixelBufferForItemTime:time]) return NULL;
        CVPixelBufferRef pixels = [video.output copyPixelBufferForItemTime:time itemTimeForDisplay:NULL];
        if (!pixels) return NULL;
        *width = (uint32_t)CVPixelBufferGetWidth(pixels);
        *height = (uint32_t)CVPixelBufferGetHeight(pixels);
        uint8_t *result = *width <= 4096 && *height <= 4096 ? malloc((size_t)*width * *height * 4) : NULL;
        if (result) {
            CVPixelBufferLockBaseAddress(pixels, kCVPixelBufferLock_ReadOnly);
            const uint8_t *base = CVPixelBufferGetBaseAddress(pixels);
            size_t stride = CVPixelBufferGetBytesPerRow(pixels);
            size_t row = (size_t)*width * 4;
            for (uint32_t index = 0; index < *height; ++index) {
                memcpy(result + index * row, base + index * stride, row);
            }
            CVPixelBufferUnlockBaseAddress(pixels, kCVPixelBufferLock_ReadOnly);
        }
        CVPixelBufferRelease(pixels);
        return result;
    }
}

void peregrine_movie_free(void *bytes) { free(bytes); }
