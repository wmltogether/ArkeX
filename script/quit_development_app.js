ObjC.import("AppKit");

function run([bundle]) {
  const path = ObjC.unwrap($.NSURL.fileURLWithPath(bundle).URLByResolvingSymlinksInPath.path);
  const running = $.NSRunningApplication.runningApplicationsWithBundleIdentifier("com.arkex.app");
  const instances = [];
  for (let index = 0; index < running.count; index++) {
    const app = running.objectAtIndex(index);
    const runningPath = ObjC.unwrap(app.bundleURL.URLByResolvingSymlinksInPath.path);
    if (runningPath === path) {
      instances.push(app);
    }
  }
  for (const app of instances) {
    app.terminate;
  }
  const deadline = Date.now() + 10_000;
  while (instances.some(app => !app.isTerminated)) {
    if (Date.now() >= deadline) {
      throw new Error("The development app is still quitting. Wait for it to close before running again.");
    }
    $.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(0.1));
  }
}
