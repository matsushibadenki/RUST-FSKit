#import "../macos/Extension/Bridge.h"

NS_ASSUME_NONNULL_BEGIN

void testFSKitCompletion(BlockCompletionVolume *volume, FSItem *file, off_t offset, size_t length,
                         NSError * _Nullable status, FSOperationID operationID,
                         void (^reply)(FSCompleteIOResult * _Nullable, NSError * _Nullable));

NS_ASSUME_NONNULL_END
