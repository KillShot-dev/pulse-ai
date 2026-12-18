// pulse_shim.m — small Objective-C shim compiled by build.rs.
// Surfaces three AppKit-era APIs the Rust shell needs and that have
// no C API: SMAppService status (Startup inventory), the live
// NSDockTile content view (Settings → Live Dock icon), and
// UNUserNotificationCenter delivery (AlertService). Also
// NSProcessInfo.thermalState and the Bonjour service name
// (NSHost.localizedName), both one-liners here instead of FFI sagas.
//
// The Dock view ports the Swift build's DockPulseNSView.drawRect
// (Services/DockPulseController.swift) point for point: charcoal
// plate, brand ring, ECG trace from real CPU history (synthetic
// spike only as the first-seconds fallback), bottom load bar, and
// the badge rule (percent shown only at >= 8).

#import <Foundation/Foundation.h>
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ServiceManagement/ServiceManagement.h>
#import <UserNotifications/UserNotifications.h>
#import <os/lock.h>

// ---------------------------------------------------------------- SMAppService

// SMAppServiceStatus: 0 = NotRegistered, 1 = Enabled,
// 2 = RequiresApproval, 3 = NotFound. -1 = API error / no service.
long pulse_shim_sm_status(const char *plist_name) {
  @autoreleasepool {
    NSString *name = [NSString stringWithUTF8String:plist_name];
    SMAppService *svc = [SMAppService agentServiceWithPlistName:name];
    if (svc == nil) return -1;
    return (long)svc.status;
  }
}

// ---------------------------------------------------------------- system info

// NSProcessInfoThermalState: 0 nominal, 1 fair, 2 serious, 3 critical.
long pulse_shim_thermal_state(void) {
  return (long)[[NSProcessInfo processInfo] thermalState];
}

// 1 while the main display is asleep (the presentation
// reconciler's display-sleep input — Neon 038 R01: the backend
// cadence gates on window state, and this is the signal that
// covers "window visible but nothing is painting").
long pulse_shim_display_asleep(void) {
  return CGDisplayIsAsleep(CGMainDisplayID()) ? 1 : 0;
}

// 1 while Low Power Mode is enabled (NSProcessInfo) — the
// insights/fleet backoff gate (Neon 038 R21/R39).
long pulse_shim_low_power_mode(void) {
  return [[NSProcessInfo processInfo] isLowPowerModeEnabled] ? 1 : 0;
}

// Writes the Bonjour-facing machine name (NSHost.localizedName —
// what Swift's NetService used) into buf. Returns byte count or -1.
long pulse_shim_computer_name(char *buf, long cap) {
  @autoreleasepool {
    NSString *name = [[NSHost currentHost] localizedName];
    if (name == nil) name = [[NSHost currentHost] name];
    if (name == nil) return -1;
    NSData *data = [name dataUsingEncoding:NSUTF8StringEncoding];
    long n = (long)[data length];
    if (n >= cap) n = cap - 1;
    memcpy(buf, [data bytes], n);
    buf[n] = 0;
    return n;
  }
}

// ---------------------------------------------------------------- Dock tile

// Neon 038 R45: constant CGColors created once under dispatch_once.
static CGColorRef gDockBrand = NULL;
static CGColorRef gDockBrandGlow = NULL;
static CGColorRef gDockViolet = NULL;
static CGColorRef gDockVioletGlow = NULL;
static CGColorRef gDockSky = NULL;
static CGColorRef gDockWarm = NULL;
static CGColorRef gDockWarmGlow = NULL;
static CGColorRef gDockHot = NULL;
static CGColorRef gDockHotGlow = NULL;
static CGColorRef gDockRim = NULL;
static CGColorRef gDockTrackOuter = NULL;
static CGColorRef gDockTrackInner = NULL;
static CGColorRef gDockShadow = NULL;

static CGColorRef pulse_dock_color(CGFloat r, CGFloat g, CGFloat b, CGFloat a) {
  CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
  CGFloat comps[4] = {r, g, b, a};
  CGColorRef c = CGColorCreate(cs, comps);
  CGColorSpaceRelease(cs);
  return c;
}

static void pulse_dock_colors(void) {
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    gDockBrand      = pulse_dock_color(0.243, 0.902, 0.769, 1.0);   // #3EE6C4 Pulse Mint
    gDockBrandGlow  = pulse_dock_color(0.243, 0.902, 0.769, 0.55);
    gDockViolet     = pulse_dock_color(0.655, 0.545, 0.980, 1.0);   // #A78BFA Electric Violet
    gDockVioletGlow = pulse_dock_color(0.655, 0.545, 0.980, 0.50);
    gDockSky        = pulse_dock_color(0.220, 0.741, 0.973, 1.0);   // #38BDF8 Sky
    gDockWarm       = pulse_dock_color(0.961, 0.620, 0.043, 1.0);   // #F59E0B Amber
    gDockWarmGlow   = pulse_dock_color(0.961, 0.620, 0.043, 0.55);
    gDockHot        = pulse_dock_color(0.941, 0.322, 0.322, 1.0);   // #F05252 Coral Red
    gDockHotGlow    = pulse_dock_color(0.941, 0.322, 0.322, 0.55);
    gDockRim        = pulse_dock_color(1.0,   1.0,   1.0,   0.16);
    gDockTrackOuter = pulse_dock_color(1.0,   1.0,   1.0,   0.09);
    gDockTrackInner = pulse_dock_color(1.0,   1.0,   1.0,   0.065);
    gDockShadow     = pulse_dock_color(0.0,   0.0,   0.0,   0.50);
  });
}

@interface PulseDockView : NSView
@property(nonatomic) double cpu;
@property(nonatomic) double gpu;      // < 0 means unavailable
@property(nonatomic) double mem;      // 0..1
@property(nonatomic) long aiState;    // 0 offline, 1 online, 2 generating
@property(nonatomic, strong) NSArray<NSNumber *> *history;
@property(nonatomic) CGLayerRef plateLayer;
@property(nonatomic) NSSize plateSize;
@end

@implementation PulseDockView
- (BOOL)isFlipped {
  return YES;
}

- (void)dealloc {
  if (_plateLayer != NULL) {
    CGLayerRelease(_plateLayer);
    _plateLayer = NULL;
  }
}

- (CGLayerRef)plateLayerForContext:(CGContextRef)ctx bounds:(NSRect)bounds {
  if (self.plateLayer != NULL &&
      self.plateSize.width == NSWidth(bounds) &&
      self.plateSize.height == NSHeight(bounds)) {
    return self.plateLayer;
  }
  if (self.plateLayer != NULL) {
    CGLayerRelease(self.plateLayer);
    self.plateLayer = NULL;
  }
  CGLayerRef layer = CGLayerCreateWithContext(ctx, bounds.size, NULL);
  if (layer == NULL) return NULL;
  CGContextRef lctx = CGLayerGetContext(layer);

  // Flip the layer context to match isFlipped=YES top-down coordinates.
  CGContextTranslateCTM(lctx, 0, bounds.size.height);
  CGContextScaleCTM(lctx, 1.0, -1.0);

  CGFloat w = bounds.size.width;
  CGFloat h = bounds.size.height;
  CGRect plate = CGRectInset(CGRectMake(0, 0, w, h), w * 0.082, h * 0.082);
  CGFloat radius = plate.size.width * 0.228;
  CGPathRef squircle = CGPathCreateWithRoundedRect(plate, radius, radius, NULL);

  // Soft native Dock drop shadow
  CGContextSaveGState(lctx);
  CGContextSetShadowWithColor(lctx, CGSizeMake(0, -3), 6.0, gDockShadow);
  CGContextAddPath(lctx, squircle);
  CGColorRef baseFill = pulse_dock_color(0.055, 0.075, 0.115, 1.0);
  CGContextSetFillColorWithColor(lctx, baseFill);
  CGContextFillPath(lctx);
  CGColorRelease(baseFill);
  CGContextRestoreGState(lctx);

  // Clipped layered Obsidian Glass interior
  CGContextSaveGState(lctx);
  CGContextAddPath(lctx, squircle);
  CGContextClip(lctx);

  CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
  CGFloat bgComps[12] = {
    0.115, 0.155, 0.228, 1.0,  // top luminous slate-navy
    0.055, 0.078, 0.122, 1.0,  // mid obsidian
    0.028, 0.040, 0.065, 1.0   // bottom deep midnight
  };
  CGFloat bgLocs[3] = {0.0, 0.55, 1.0};
  CGGradientRef bgGrad = CGGradientCreateWithColorComponents(cs, bgComps, bgLocs, 3);
  CGContextDrawLinearGradient(
      lctx, bgGrad,
      CGPointMake(w * 0.5, CGRectGetMinY(plate)),
      CGPointMake(w * 0.5, CGRectGetMaxY(plate)), 0);
  CGGradientRelease(bgGrad);

  // Top studio radial highlight (subtle Pulse Mint + Violet glass sheen)
  CGFloat glowComps[12] = {
    0.243, 0.902, 0.769, 0.16,
    0.655, 0.545, 0.980, 0.05,
    0.055, 0.078, 0.122, 0.0
  };
  CGFloat glowLocs[3] = {0.0, 0.52, 1.0};
  CGGradientRef glowGrad = CGGradientCreateWithColorComponents(cs, glowComps, glowLocs, 3);
  CGContextDrawRadialGradient(
      lctx, glowGrad,
      CGPointMake(w * 0.5, CGRectGetMinY(plate) + plate.size.height * 0.08), 0,
      CGPointMake(w * 0.5, CGRectGetMinY(plate) + plate.size.height * 0.35), plate.size.width * 0.72, 0);
  CGGradientRelease(glowGrad);
  CGColorSpaceRelease(cs);

  // Recessed outer CPU + inner GPU arc tracks (250 deg sweep, open at bottom)
  CGPoint center = CGPointMake(w * 0.5, h * 0.425);
  CGFloat startA = 145.0 * M_PI / 180.0;
  CGFloat endA   = 395.0 * M_PI / 180.0;
  CGContextSetLineCap(lctx, kCGLineCapRound);

  CGContextSetStrokeColorWithColor(lctx, gDockTrackOuter);
  CGContextSetLineWidth(lctx, w * 0.048);
  CGContextAddArc(lctx, center.x, center.y, w * 0.272, startA, endA, 0);
  CGContextStrokePath(lctx);

  CGContextSetStrokeColorWithColor(lctx, gDockTrackInner);
  CGContextSetLineWidth(lctx, w * 0.032);
  CGContextAddArc(lctx, center.x, center.y, w * 0.205, startA, endA, 0);
  CGContextStrokePath(lctx);

  // Recessed bottom memory pill track
  CGRect memTrack = CGRectMake(w * 0.20, h * 0.805, w * 0.60, h * 0.042);
  CGPathRef memTrackPath = CGPathCreateWithRoundedRect(memTrack, memTrack.size.height * 0.5, memTrack.size.height * 0.5, NULL);
  CGContextSetFillColorWithColor(lctx, gDockTrackOuter);
  CGContextAddPath(lctx, memTrackPath);
  CGContextFillPath(lctx);
  CGPathRelease(memTrackPath);

  CGContextRestoreGState(lctx);

  // Crisp inner glass rim
  CGRect rimRect = CGRectInset(plate, 0.8, 0.8);
  CGPathRef rimPath = CGPathCreateWithRoundedRect(rimRect, radius - 0.8, radius - 0.8, NULL);
  CGContextAddPath(lctx, rimPath);
  CGContextSetStrokeColorWithColor(lctx, gDockRim);
  CGContextSetLineWidth(lctx, 1.4);
  CGContextStrokePath(lctx);
  CGPathRelease(rimPath);
  CGPathRelease(squircle);

  self.plateLayer = layer;
  self.plateSize = bounds.size;
  return layer;
}

- (void)drawRect:(NSRect)dirtyRect {
  (void)dirtyRect;
  CGContextRef ctx = [[NSGraphicsContext currentContext] CGContext];
  if (ctx == NULL) return;
  NSRect bounds = self.bounds;
  CGFloat w = NSWidth(bounds);
  CGFloat h = NSHeight(bounds);
  pulse_dock_colors();

  // 1. Replay cached Obsidian Glass plate + recessed tracks
  CGLayerRef plate = [self plateLayerForContext:ctx bounds:bounds];
  if (plate != NULL) {
    CGContextSaveGState(ctx);
    CGContextTranslateCTM(ctx, 0, h);
    CGContextScaleCTM(ctx, 1.0, -1.0);
    CGContextDrawLayerAtPoint(ctx, CGPointZero, plate);
    CGContextRestoreGState(ctx);
  }

  double cpu = fmin(fmax(self.cpu, 0.0), 1.0);
  double gpu = self.gpu >= 0.0 ? fmin(fmax(self.gpu, 0.0), 1.0) : -1.0;
  double mem = fmin(fmax(self.mem, 0.0), 1.0);

  CGColorRef cpuStroke = cpu < 0.60 ? gDockBrand : (cpu < 0.85 ? gDockWarm : gDockHot);
  CGColorRef cpuGlow   = cpu < 0.60 ? gDockBrandGlow : (cpu < 0.85 ? gDockWarmGlow : gDockHotGlow);

  CGPoint center = CGPointMake(w * 0.5, h * 0.425);
  CGFloat startA = 145.0 * M_PI / 180.0;
  CGFloat sweep  = 250.0 * M_PI / 180.0;

  // 2. Outer live CPU arc with soft glow
  CGFloat cpuSweep = sweep * (CGFloat)fmax(cpu, 0.025);
  CGContextSaveGState(ctx);
  CGContextSetLineCap(ctx, kCGLineCapRound);
  CGContextSetShadowWithColor(ctx, CGSizeZero, 5.5, cpuGlow);
  CGContextSetStrokeColorWithColor(ctx, cpuStroke);
  CGContextSetLineWidth(ctx, w * 0.048);
  CGContextAddArc(ctx, center.x, center.y, w * 0.272, startA, startA + cpuSweep, 0);
  CGContextStrokePath(ctx);
  CGContextRestoreGState(ctx);

  // 3. Inner live GPU arc in Electric Violet (when GPU reading available)
  if (gpu >= 0.0) {
    CGFloat gpuSweep = sweep * (CGFloat)fmax(gpu, 0.025);
    CGContextSaveGState(ctx);
    CGContextSetLineCap(ctx, kCGLineCapRound);
    CGContextSetShadowWithColor(ctx, CGSizeZero, 4.5, gDockVioletGlow);
    CGContextSetStrokeColorWithColor(ctx, gDockViolet);
    CGContextSetLineWidth(ctx, w * 0.032);
    CGContextAddArc(ctx, center.x, center.y, w * 0.205, startA, startA + gpuSweep, 0);
    CGContextStrokePath(ctx);
    CGContextRestoreGState(ctx);
  }

  // 4. Crisp live CPU percentage centered in the dial (no ugly red badge!)
  long pct = lround(cpu * 100.0);
  NSString *pctStr = [NSString stringWithFormat:@"%ld%%", pct];
  CGFloat fontSize = pct >= 100 ? w * 0.125 : w * 0.148;
  NSFont *numFont = [NSFont monospacedDigitSystemFontOfSize:fontSize weight:NSFontWeightBold];
  NSMutableParagraphStyle *ps = [[NSMutableParagraphStyle alloc] init];
  ps.alignment = NSTextAlignmentCenter;
  NSDictionary *numAttrs = @{
    NSFontAttributeName: numFont,
    NSForegroundColorAttributeName: [NSColor colorWithSRGBRed:0.95 green:0.97 blue:0.99 alpha:1.0],
    NSParagraphStyleAttributeName: ps
  };
  NSSize numSz = [pctStr sizeWithAttributes:numAttrs];
  CGRect numRect = CGRectMake(0, center.y - numSz.height * 0.62, w, numSz.height);
  [pctStr drawInRect:numRect withAttributes:numAttrs];

  NSString *subStr = gpu >= 0.05
      ? [NSString stringWithFormat:@"GPU %ld%%", lround(gpu * 100.0)]
      : @"CPU";
  NSFont *subFont = [NSFont monospacedDigitSystemFontOfSize:w * 0.064 weight:NSFontWeightSemibold];
  NSColor *subCol = gpu >= 0.05
      ? [NSColor colorWithSRGBRed:0.74 green:0.66 blue:0.99 alpha:0.96]
      : [NSColor colorWithSRGBRed:0.58 green:0.64 blue:0.72 alpha:0.90];
  NSDictionary *subAttrs = @{
    NSFontAttributeName: subFont,
    NSForegroundColorAttributeName: subCol,
    NSParagraphStyleAttributeName: ps
  };
  NSSize subSz = [subStr sizeWithAttributes:subAttrs];
  [subStr drawInRect:CGRectMake(0, center.y + numSz.height * 0.22, w, subSz.height) withAttributes:subAttrs];

  // 5. Live glowing ECG waveform sparkline with gradient area fill
  CGRect waveRect = CGRectMake(w * 0.195, h * 0.625, w * 0.61, h * 0.145);
  NSArray<NSNumber *> *history = self.history;
  NSUInteger n = [history count];
  CGMutablePathRef linePath = CGPathCreateMutable();
  CGMutablePathRef areaPath = CGPathCreateMutable();
  CGPoint lastPt = CGPointMake(CGRectGetMaxX(waveRect), CGRectGetMidY(waveRect));

  if (n > 1) {
    NSUInteger drawn = n > 28 ? 28 : n;
    double scaleMax = 0.35;
    for (NSUInteger i = 0; i < n; i++) {
      double v = [history[i] doubleValue];
      if (v > scaleMax) scaleMax = v;
    }
    for (NSUInteger j = 0; j < drawn; j++) {
      NSUInteger i = (j * (n - 1)) / (drawn - 1 > 0 ? drawn - 1 : 1);
      CGFloat t = (CGFloat)j / (CGFloat)(drawn - 1 > 0 ? drawn - 1 : 1);
      CGFloat x = CGRectGetMinX(waveRect) + t * CGRectGetWidth(waveRect);
      double raw = fmin(fmax([history[i] doubleValue], 0.0), 1.0);
      CGFloat norm = (CGFloat)fmin(raw / scaleMax, 1.0);
      CGFloat y = CGRectGetMaxY(waveRect) - norm * CGRectGetHeight(waveRect) * 0.88 - 1.5;
      if (j == 0) {
        CGPathMoveToPoint(linePath, NULL, x, y);
        CGPathMoveToPoint(areaPath, NULL, x, CGRectGetMaxY(waveRect));
        CGPathAddLineToPoint(areaPath, NULL, x, y);
      } else {
        CGPathAddLineToPoint(linePath, NULL, x, y);
        CGPathAddLineToPoint(areaPath, NULL, x, y);
      }
      lastPt = CGPointMake(x, y);
    }
    CGPathAddLineToPoint(areaPath, NULL, lastPt.x, CGRectGetMaxY(waveRect));
    CGPathCloseSubpath(areaPath);
  } else {
    // First-second smooth Pulse heartbeat fallback
    int steps = 32;
    CGFloat midY = CGRectGetMidY(waveRect);
    for (int i = 0; i <= steps; i++) {
      CGFloat t = (CGFloat)i / (CGFloat)steps;
      CGFloat x = CGRectGetMinX(waveRect) + t * CGRectGetWidth(waveRect);
      CGFloat spike = exp(-pow((t - 0.55) * 11.0, 2.0));
      CGFloat y = midY - (CGFloat)fmax(cpu, 0.25) * CGRectGetHeight(waveRect) * 0.65 * spike;
      if (i == 0) {
        CGPathMoveToPoint(linePath, NULL, x, y);
        CGPathMoveToPoint(areaPath, NULL, x, CGRectGetMaxY(waveRect));
        CGPathAddLineToPoint(areaPath, NULL, x, y);
      } else {
        CGPathAddLineToPoint(linePath, NULL, x, y);
        CGPathAddLineToPoint(areaPath, NULL, x, y);
      }
      lastPt = CGPointMake(x, y);
    }
    CGPathAddLineToPoint(areaPath, NULL, lastPt.x, CGRectGetMaxY(waveRect));
    CGPathCloseSubpath(areaPath);
  }

  // Translucent gradient under sparkline
  CGContextSaveGState(ctx);
  CGContextAddPath(ctx, areaPath);
  CGContextClip(ctx);
  CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
  const CGFloat *cc = CGColorGetComponents(cpuStroke);
  CGFloat areaComps[8] = { cc[0], cc[1], cc[2], 0.34, cc[0], cc[1], cc[2], 0.0 };
  CGGradientRef areaGrad = CGGradientCreateWithColorComponents(cs, areaComps, NULL, 2);
  CGContextDrawLinearGradient(
      ctx, areaGrad,
      CGPointMake(0, CGRectGetMinY(waveRect)),
      CGPointMake(0, CGRectGetMaxY(waveRect)), 0);
  CGGradientRelease(areaGrad);
  CGColorSpaceRelease(cs);
  CGContextRestoreGState(ctx);

  // Crisp glowing sparkline trace
  CGContextSaveGState(ctx);
  CGContextSetShadowWithColor(ctx, CGSizeZero, 3.0, cpuGlow);
  CGContextSetStrokeColorWithColor(ctx, cpuStroke);
  CGContextSetLineWidth(ctx, 2.1);
  CGContextSetLineJoin(ctx, kCGLineJoinRound);
  CGContextSetLineCap(ctx, kCGLineCapRound);
  CGContextAddPath(ctx, linePath);
  CGContextStrokePath(ctx);
  // Bright tip dot on latest sample
  CGContextSetFillColorWithColor(ctx, cpuStroke);
  CGContextFillEllipseInRect(ctx, CGRectMake(lastPt.x - 2.3, lastPt.y - 2.3, 4.6, 4.6));
  CGContextRestoreGState(ctx);
  CGPathRelease(linePath);
  CGPathRelease(areaPath);

  // 6. Bottom live Memory pill bar
  CGFloat memW = fmax(h * 0.042, w * 0.60 * (CGFloat)mem);
  CGRect memFill = CGRectMake(w * 0.20, h * 0.805, memW, h * 0.042);
  CGPathRef memPath = CGPathCreateWithRoundedRect(memFill, memFill.size.height * 0.5, memFill.size.height * 0.5, NULL);
  CGColorRef memColor = mem < 0.72 ? gDockSky : (mem < 0.88 ? gDockWarm : gDockHot);
  CGContextSetFillColorWithColor(ctx, memColor);
  CGContextAddPath(ctx, memPath);
  CGContextFillPath(ctx);
  CGPathRelease(memPath);

  // 7. Top-right live AI engine status jewel (mint = online, violet = generating)
  if (self.aiState > 0) {
    CGPoint jewel = CGPointMake(w * 0.785, h * 0.215);
    CGColorRef jCol = self.aiState >= 2 ? gDockViolet : gDockBrand;
    CGColorRef jHalo = self.aiState >= 2 ? gDockVioletGlow : gDockBrandGlow;
    CGContextSaveGState(ctx);
    CGContextSetShadowWithColor(ctx, CGSizeZero, 5.0, jHalo);
    CGContextSetFillColorWithColor(ctx, jCol);
    CGFloat jr = self.aiState >= 2 ? 4.2 : 3.5;
    CGContextFillEllipseInRect(ctx, CGRectMake(jewel.x - jr, jewel.y - jr, jr * 2.0, jr * 2.0));
    CGContextRestoreGState(ctx);
  }
}
@end

static PulseDockView *gDockView = nil;

// Neon 038 R45 quantized-redraw state, protected by an unfair lock.
static os_unfair_lock gDockLock = OS_UNFAIR_LOCK_INIT;
static long gDockQuantCpu = -1;
static long gDockQuantGpu = -999;
static long gDockQuantMem = -1;
static long gDockQuantAi  = -1;
static long gDockQuantHist[64];
static long gDockQuantN = -1;

void pulse_shim_dock_set_enabled(int on) {
  os_unfair_lock_lock(&gDockLock);
  gDockQuantCpu = -1;
  gDockQuantGpu = -999;
  gDockQuantMem = -1;
  gDockQuantAi  = -1;
  gDockQuantN   = -1;
  os_unfair_lock_unlock(&gDockLock);
  dispatch_async(dispatch_get_main_queue(), ^{
    NSDockTile *tile = [[NSApplication sharedApplication] dockTile];
    if (on) {
      if (gDockView == nil) {
        gDockView = [[PulseDockView alloc] initWithFrame:NSMakeRect(0, 0, 128, 128)];
        gDockView.cpu = 0;
        gDockView.gpu = -1;
        gDockView.mem = 0;
        gDockView.aiState = 0;
        gDockView.history = @[];
      }
      tile.contentView = gDockView;
      tile.badgeLabel = nil;
      [gDockView setNeedsDisplay:YES];
      [tile display];
    } else {
      tile.contentView = nil;
      tile.badgeLabel = nil;
      [tile display];
      gDockView = nil;
    }
  });
}

void pulse_shim_dock_update(double cpu, double gpu, double mem, long ai_state, const double *hist, long n) {
  long qcpu = lround(cpu * 100.0); // 1% steps so the centered numeral stays exact
  long qgpu = gpu >= 0.0 ? lround(gpu * 50.0) : -1;
  long qmem = lround(mem * 50.0);
  long qn = n > 64 ? 64 : n;
  long qhist[64];
  for (long i = 0; i < qn; i++) qhist[i] = lround(hist[i] * 50.0);
  os_unfair_lock_lock(&gDockLock);
  if (qcpu == gDockQuantCpu && qgpu == gDockQuantGpu && qmem == gDockQuantMem &&
      ai_state == gDockQuantAi && qn == gDockQuantN &&
      memcmp(qhist, gDockQuantHist, sizeof(long) * (NSUInteger)(qn > 0 ? qn : 0)) == 0) {
    os_unfair_lock_unlock(&gDockLock);
    return;
  }
  gDockQuantCpu = qcpu;
  gDockQuantGpu = qgpu;
  gDockQuantMem = qmem;
  gDockQuantAi  = ai_state;
  gDockQuantN   = qn;
  memcpy(gDockQuantHist, qhist, sizeof(long) * (NSUInteger)(qn > 0 ? qn : 0));
  os_unfair_lock_unlock(&gDockLock);
  NSMutableArray<NSNumber *> *copy = [NSMutableArray arrayWithCapacity:(NSUInteger)(n > 0 ? n : 0)];
  for (long i = 0; i < n; i++) [copy addObject:@(hist[i])];
  dispatch_async(dispatch_get_main_queue(), ^{
    if (gDockView == nil) return;
    NSDockTile *tile = [[NSApplication sharedApplication] dockTile];
    gDockView.cpu = cpu;
    gDockView.gpu = gpu;
    gDockView.mem = mem;
    gDockView.aiState = ai_state;
    gDockView.history = copy;
    tile.badgeLabel = nil;
    [gDockView setNeedsDisplay:YES];
    [tile display];
  });
}

// ---------------------------------------------------------------- notifications

void pulse_shim_notify_request_auth(void) {
  @autoreleasepool {
    UNUserNotificationCenter *center = [UNUserNotificationCenter currentNotificationCenter];
    [center requestAuthorizationWithOptions:(UNAuthorizationOptionAlert | UNAuthorizationOptionSound)
                          completionHandler:^(BOOL granted, NSError *error) { (void)granted; (void)error; }];
  }
}

// UNAuthorizationStatus: 0 notDetermined, 1 denied, 2 authorized,
// 3 provisional, 4 ephemeral. -1 = timed out / unavailable.
long pulse_shim_notify_auth_status(void) {
  __block long result = -1;
  dispatch_semaphore_t sem = dispatch_semaphore_create(0);
  @autoreleasepool {
    UNUserNotificationCenter *center = [UNUserNotificationCenter currentNotificationCenter];
    [center getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
      result = (long)settings.authorizationStatus;
      dispatch_semaphore_signal(sem);
    }];
  }
  if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) != 0) return -1;
  return result;
}

// Posts a local notification now. Returns 0 when the center accepted
// the request, otherwise the NSError code (or -2 on timeout).
long pulse_shim_notify_post(const char *title, const char *body) {
  __block long result = -2;
  dispatch_semaphore_t sem = dispatch_semaphore_create(0);
  @autoreleasepool {
    UNMutableNotificationContent *content = [[UNMutableNotificationContent alloc] init];
    content.title = [NSString stringWithUTF8String:title];
    content.body = [NSString stringWithUTF8String:body];
    content.sound = [UNNotificationSound defaultSound];
    NSString *identifier = [NSString stringWithFormat:@"pulseai.alert.%@", [[NSUUID UUID] UUIDString]];
    UNNotificationRequest *request = [UNNotificationRequest requestWithIdentifier:identifier
                                                                            content:content
                                                                            trigger:nil];
    UNUserNotificationCenter *center = [UNUserNotificationCenter currentNotificationCenter];
    [center addNotificationRequest:request withCompletionHandler:^(NSError *error) {
      result = error ? (long)error.code : 0;
      dispatch_semaphore_signal(sem);
    }];
  }
  if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC)) != 0) return -2;
  return result;
}

// ---------------------------------------------------------------- Finder reveal

// Reveals a local file/folder in Finder via NSWorkspace (no shell).
long pulse_shim_reveal_in_finder(const char *path) {
  if (path == NULL || path[0] == 0) return -1;
  @autoreleasepool {
    NSString *nsPath = [NSString stringWithUTF8String:path];
    if (nsPath == nil) return -1;
    NSURL *url = [NSURL fileURLWithPath:nsPath];
    if (url == nil) return -1;
    dispatch_async(dispatch_get_main_queue(), ^{
      [[NSWorkspace sharedWorkspace] activateFileViewerSelectingURLs:@[url]];
    });
    return 0;
  }
}
