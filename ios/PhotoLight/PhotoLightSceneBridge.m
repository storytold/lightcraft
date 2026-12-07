#import "PhotoLightSceneBridge.h"
#import <objc/runtime.h>

static __weak UIWindowScene *photoLightActiveScene = nil;
static IMP photoLightOriginalInitWithFrame = NULL;
static IMP photoLightOriginalSetScreen = NULL;
static BOOL photoLightHooksInstalled = NO;

static void PhotoLightAttachWindowToScene(UIWindow *window) {
    UIWindowScene *scene = photoLightActiveScene;
    if (window == nil || scene == nil) {
        return;
    }

    if (window.windowScene != scene) {
        window.windowScene = scene;
    }

    CGRect sceneBounds = scene.coordinateSpace.bounds;
    if (!CGRectEqualToRect(window.frame, sceneBounds)) {
        window.frame = sceneBounds;
    }
}

static UIWindow *PhotoLightWindowInitWithFrame(
    UIWindow *window,
    SEL selector,
    CGRect frame
) {
    typedef UIWindow *(*InitWithFrameFunction)(id, SEL, CGRect);
    InitWithFrameFunction original = (InitWithFrameFunction)photoLightOriginalInitWithFrame;
    UIWindow *createdWindow = original(window, selector, frame);
    PhotoLightAttachWindowToScene(createdWindow);
    return createdWindow;
}

static void PhotoLightWindowSetScreen(
    UIWindow *window,
    SEL selector,
    UIScreen *screen
) {
    if (photoLightActiveScene != nil) {
        // A scene owns its screen. Winit's legacy setScreen: call must not
        // override the screen selected by UIKit for this window scene.
        PhotoLightAttachWindowToScene(window);
        return;
    }

    typedef void (*SetScreenFunction)(id, SEL, UIScreen *);
    SetScreenFunction original = (SetScreenFunction)photoLightOriginalSetScreen;
    original(window, selector, screen);
}

static IMP PhotoLightInstallInstanceHook(
    Class targetClass,
    SEL selector,
    IMP replacement
) {
    Method method = class_getInstanceMethod(targetClass, selector);
    if (method == NULL) {
        return NULL;
    }

    IMP original = method_getImplementation(method);
    const char *types = method_getTypeEncoding(method);

    // Add an override to UIWindow when the implementation is inherited,
    // rather than accidentally replacing UIView's implementation globally.
    if (class_addMethod(targetClass, selector, replacement, types)) {
        return original;
    }

    return method_setImplementation(method, replacement);
}

static void PhotoLightInstallWindowHooks(void) {
    if (photoLightHooksInstalled) {
        return;
    }

    photoLightOriginalInitWithFrame = PhotoLightInstallInstanceHook(
        UIWindow.class,
        @selector(initWithFrame:),
        (IMP)PhotoLightWindowInitWithFrame
    );
    photoLightOriginalSetScreen = PhotoLightInstallInstanceHook(
        UIWindow.class,
        @selector(setScreen:),
        (IMP)PhotoLightWindowSetScreen
    );

    photoLightHooksInstalled =
        photoLightOriginalInitWithFrame != NULL &&
        photoLightOriginalSetScreen != NULL;
}

void PhotoLightSetWindowScene(UIWindowScene *scene) {
    NSCAssert([NSThread isMainThread], @"UIKit scene setup must run on the main thread");

    photoLightActiveScene = scene;
    PhotoLightInstallWindowHooks();

    // Also catch a Winit window if it was created before UIKit connected
    // the first scene. Newly created Winit windows are handled by the hooks.
    for (UIWindow *window in UIApplication.sharedApplication.windows) {
        PhotoLightAttachWindowToScene(window);
    }
}
