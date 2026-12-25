#import "MacBridge.h"

// Send the documented Objective-C message with a nullable status, including
// nil on success. This exercises the FSKit selector rather than the Swift hook.
@protocol DocumentedBlockCompletion
- (void)completeIOForFile:(FSItem *)file
                   offset:(off_t)offset
                   length:(size_t)length
                   status:(NSError * _Nullable)status
                    flags:(FSCompleteIOFlags)flags
              operationID:(FSOperationID)operationID
             replyHandler:(void (^)(FSCompleteIOResult * _Nullable, NSError * _Nullable))reply;
@end

void testFSKitCompletion(BlockCompletionVolume *volume, FSItem *file, off_t offset, size_t length,
                         NSError * _Nullable status, FSOperationID operationID,
                         void (^reply)(FSCompleteIOResult * _Nullable, NSError * _Nullable)) {
    [(id<DocumentedBlockCompletion>)volume completeIOForFile:file offset:offset length:length
        status:status flags:FSCompleteIOFlagsRead operationID:operationID replyHandler:reply];
}
