// Standalone native regression: compile with -fobjc-arc -fblocks and link Foundation/ImageCaptureCore.
// This uses owned fakes; no browser or physical device is opened.
#import "../src/macos/portable/image_capture.m"
#include <assert.h>

@interface ThumbnailFile : NSObject
@property(nonatomic) unsigned int ptpObjectHandle;
@property(nonatomic, strong) NSData *bytes;
@property(nonatomic) BOOL fail;
@property(nonatomic) NSUInteger calls;
@end
@implementation ThumbnailFile
// The bridge's file index deliberately only accepts ICCameraFile instances.
- (BOOL)isKindOfClass:(Class)kind {
    return kind == ICCameraFile.class || [super isKindOfClass:kind];
}
- (void)requestThumbnailDataWithOptions:(NSDictionary *)options
                           completion:(void (^)(NSData *, NSError *))completion {
    self.calls++;
    completion(self.bytes, self.fail ? [NSError errorWithDomain:@"fixture" code:1 userInfo:nil] : nil);
}
@end

@interface ThumbnailCamera : NSObject
@property(nonatomic, weak) id delegate;
@property(nonatomic) NSUInteger commands;
@property(nonatomic, strong) NSData *bytes;
@end
@implementation ThumbnailCamera
- (BOOL)isKindOfClass:(Class)kind {
    return kind == ICCameraDevice.class || [super isKindOfClass:kind];
}
- (NSInteger)usbVendorID { return 0; }
- (NSInteger)usbProductID { return 0; }
- (NSInteger)usbLocationID { return 0; }
- (NSArray *)capabilities { return @[ICCameraDeviceCanAcceptPTPCommands]; }
- (void)requestOpenSessionWithOptions:(NSDictionary *)options completion:(void (^)(NSError *))completion {
    completion(nil);
}
- (BOOL)hasOpenSession { return YES; }
- (NSArray *)mediaFiles {
    assert(!"Thumbnail routing must not request the full media catalog");
    return nil;
}
- (void)requestSendPTPCommand:(NSData *)packet outData:(NSData *)out
                  completion:(void (^)(NSData *, NSData *, NSError *))completion {
    self.commands++;
    uint32_t response[] = {12, 3 | ((uint32_t)0x2001 << 16), 0};
    memcpy(&response[2], (const uint8_t *)packet.bytes + 8, 4);
    completion(self.bytes, [NSData dataWithBytes:response length:sizeof(response)], nil);
}
- (void)requestCloseSessionWithOptions:(NSDictionary *)options completion:(void (^)(NSError *))completion {
    completion(nil);
}
@end

static void checkReply(arkex_ic_reply reply, NSData *expected) {
    assert(!reply.error && reply.data_size == expected.length && reply.response_size == 12);
    assert(memcmp(reply.data, expected.bytes, expected.length) == 0);
    uint16_t status;
    uint32_t transaction;
    memcpy(&status, (const uint8_t *)reply.response + 6, 2);
    memcpy(&transaction, (const uint8_t *)reply.response + 8, 4);
    assert(status == 0x2001 && transaction == 37);
    free(reply.data); free(reply.response); free(reply.error);
}

int main(void) {
    @autoreleasepool {
        ArkeMtpSession *session = [ArkeMtpSession new];
        ThumbnailCamera *camera = [ThumbnailCamera new];
        camera.bytes = [@"protocol" dataUsingEncoding:NSUTF8StringEncoding];
        session.pending = [ArkeMtpReply new];
        [session considerDevice:(ICDevice *)camera];
        ThumbnailFile *file = [ThumbnailFile new];
        file.ptpObjectHandle = 91;
        file.bytes = [@"framework" dataUsingEncoding:NSUTF8StringEncoding];
        [session deviceDidBecomeReadyWithCompleteContentCatalog:session.camera];
        [session cameraDevice:session.camera didAddItems:@[(ICCameraItem *)file]];
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            dispatch_sync(dispatch_get_main_queue(), ^{ assert(session.pending == nil); });
            uint32_t packet[] = {16, 1 | ((uint32_t)0x100a << 16), 37, 91};
            checkReply(arkex_ic_command((__bridge void *)session, packet, sizeof(packet), NULL, 0), file.bytes);
            assert(file.calls == 1 && camera.commands == 0);
            dispatch_sync(dispatch_get_main_queue(), ^{ file.fail = YES; });
            checkReply(arkex_ic_command((__bridge void *)session, packet, sizeof(packet), NULL, 0), camera.bytes);
            assert(file.calls == 2 && camera.commands == 1);
            dispatch_sync(dispatch_get_main_queue(), ^{ file.fail = NO; file.bytes = nil; });
            checkReply(arkex_ic_command((__bridge void *)session, packet, sizeof(packet), NULL, 0), camera.bytes);
            assert(file.calls == 3 && camera.commands == 2);
            dispatch_sync(dispatch_get_main_queue(), ^{
                [session cameraDevice:session.camera didRemoveItems:@[(ICCameraItem *)file]];
            });
            checkReply(arkex_ic_command((__bridge void *)session, packet, sizeof(packet), NULL, 0), camera.bytes);
            assert(file.calls == 3 && camera.commands == 3);
            dispatch_sync(dispatch_get_main_queue(), ^{
                [session invalidate:@"Fixture disconnected"];
                [session cameraDevice:session.camera didAddItems:@[(ICCameraItem *)file]];
                assert(session.files.count == 0);
            });
            arkex_ic_reply closed = arkex_ic_command((__bridge void *)session, packet, sizeof(packet), NULL, 0);
            assert(closed.error && camera.commands == 3);
            free(closed.data); free(closed.response); free(closed.error);
            puts("Native thumbnail routing: 5 cases passed; no device enumeration");
            arkex_ic_stop_loop();
        });
        arkex_ic_run_loop();
    }
}
