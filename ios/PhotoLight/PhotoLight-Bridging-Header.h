#import "PhotoLightSceneBridge.h"

// Implemented in Rust (apps/lightcraft-ios/src/native.rs). `paths` is newline separated.
void photolight_picked(const char *paths);
void photolight_dropped(const char *paths);
