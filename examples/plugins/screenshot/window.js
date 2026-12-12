ObjC.import("CoreGraphics");
ObjC.import("Foundation");

function run(args) {
  const pid = Number(args[0]);
  const windows = ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo(17, 0)));
  const match = windows.find(window => window.kCGWindowOwnerPID === pid && window.kCGWindowLayer === 0
    && window.kCGWindowBounds.Width >= 280 && window.kCGWindowBounds.Height >= 180);
  if (!match) throw new Error("No Peregrine window");
  return String(match.kCGWindowNumber);
}
