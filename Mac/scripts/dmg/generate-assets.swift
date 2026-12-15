#!/usr/bin/env swift
// Generates Retina DMG artwork (`background.tiff` with @1x + @2x representations, and macOS-grid `VolumeIcon.icns`)
// for Pinnace's macOS installer disk image using the brand palette from pinnace.app and the twin-sail vectors from
// `AppIcon.icon` / `WelcomeIntro.swift`.
//
// Usage:
//   swift Mac/scripts/dmg/generate-assets.swift [--preview /path/out.png]

import AppKit
import CoreGraphics
import CoreText
import Foundation
import ImageIO
import UniformTypeIdentifiers

let scriptURL = URL(fileURLWithPath: #filePath).standardizedFileURL
let dmgDir = scriptURL.deletingLastPathComponent()
let hostRoot = dmgDir.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()

let productName = "Pinnace"
let canvasSize = CGSize(width: 660, height: 400)
let leftSlotCenter = CGPoint(x: 178, y: 204)
let rightSlotCenter = CGPoint(x: 482, y: 204)
let finderIconSize: CGFloat = 112

// MARK: - Color Helpers

func srgb(_ hex: UInt32, alpha: CGFloat = 1.0) -> CGColor {
  let r = CGFloat((hex >> 16) & 0xFF) / 255.0
  let g = CGFloat((hex >> 8) & 0xFF) / 255.0
  let b = CGFloat(hex & 0xFF) / 255.0
  return CGColor(srgbRed: r, green: g, blue: b, alpha: alpha)
}

let srgbSpace = CGColorSpace(name: CGColorSpace.sRGB)!

// MARK: - Pinnace Twin-Sail Vector Paths (1024-pt Icon Composer Space)

func parseSailSVG(_ data: String) -> CGPath {
  var tokens = data.split(separator: " ").makeIterator()
  let nextNum = { CGFloat(Double(tokens.next()!)!) }
  let path = CGMutablePath()
  var current = CGPoint.zero

  while let cmd = tokens.next() {
    switch cmd {
    case "M":
      current = CGPoint(x: nextNum(), y: nextNum())
      path.move(to: current)
    case "A":
      let r = nextNum()
      _ = nextNum()
      _ = nextNum()
      let large = nextNum() == 1
      let sweep = nextNum() == 1
      let end = CGPoint(x: nextNum(), y: nextNum())
      addSVGArc(to: path, from: current, to: end, radius: r, large: large, sweep: sweep)
      current = end
    default:
      path.closeSubpath()
    }
  }
  return path
}

func addSVGArc(
  to path: CGMutablePath, from start: CGPoint, to end: CGPoint,
  radius rawRadius: CGFloat, large: Bool, sweep: Bool
) {
  let hx = (start.x - end.x) / 2
  let hy = (start.y - end.y) / 2
  let sq = hx * hx + hy * hy
  guard sq > 1e-6 else { return }
  let r = max(rawRadius, sqrt(sq))
  let sign: CGFloat = (large == sweep) ? -1 : 1
  let factor = sign * sqrt(max(0, (r * r - sq) / sq))
  let cx = factor * hy + (start.x + end.x) / 2
  let cy = -factor * hx + (start.y + end.y) / 2
  let a0 = atan2(start.y - cy, start.x - cx)
  let a1 = atan2(end.y - cy, end.x - cx)
  path.addArc(center: CGPoint(x: cx, y: cy), radius: r, startAngle: a0, endAngle: a1, clockwise: !sweep)
}

let backSailRaw = parseSailSVG(
  "M 392.98 260.43 A 25 25 0 0 1 436.90 250.51 A 726.16 726.16 0 0 1 594.81 711.16 A 26 26 0 0 1 567.76 736.83 A 3446.50 3446.50 0 0 0 298.90 736.42 A 26 26 0 0 1 273.10 702.71 A 6187.17 6187.17 0 0 0 392.98 260.43 Z"
)
let frontSailRaw = parseSailSVG(
  "M 491.12 433.15 A 23 23 0 0 1 526.73 415.96 A 514.68 514.68 0 0 1 740.22 713.83 A 26 26 0 0 1 714.03 746.44 A 3005.12 3005.12 0 0 0 469.90 746.52 A 24 24 0 0 1 445.56 717.04 A 1989 1989 0 0 0 491.12 433.15 Z"
)

func drawBoat(
  in ctx: CGContext, rect: CGRect,
  backColor: CGColor, frontColor: CGColor,
  tiltDegrees: CGFloat = 0, opacity: CGFloat = 1.0
) {
  let src = CGRect(x: 262, y: 238, width: 490, height: 520)
  let scale = min(rect.width / src.width, rect.height / src.height)

  ctx.saveGState()
  ctx.setAlpha(opacity)
  ctx.beginTransparencyLayer(auxiliaryInfo: nil)
  ctx.translateBy(x: rect.midX, y: rect.midY)
  if tiltDegrees != 0 {
    ctx.rotate(by: tiltDegrees * .pi / 180)
  }
  ctx.scaleBy(x: scale, y: scale)
  ctx.translateBy(x: -src.midX, y: -src.midY)

  ctx.addPath(backSailRaw)
  ctx.setFillColor(backColor)
  ctx.fillPath()

  ctx.addPath(frontSailRaw)
  ctx.setAlpha(0.90)
  ctx.setFillColor(frontColor)
  ctx.fillPath()

  ctx.endTransparencyLayer()
  ctx.restoreGState()
}

// MARK: - Top-Left Drawing & Typography Helpers

func makeTopLeftBitmap(size: CGSize, scale: CGFloat, draw: (CGContext) -> Void) -> CGImage {
  let pxW = Int((size.width * scale).rounded())
  let pxH = Int((size.height * scale).rounded())
  let ctx = CGContext(
    data: nil,
    width: pxW,
    height: pxH,
    bitsPerComponent: 8,
    bytesPerRow: 0,
    space: srgbSpace,
    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
  )!
  ctx.interpolationQuality = .high
  ctx.setAllowsAntialiasing(true)
  ctx.setShouldAntialias(true)

  ctx.translateBy(x: 0, y: CGFloat(pxH))
  ctx.scaleBy(x: scale, y: -scale)
  draw(ctx)
  return ctx.makeImage()!
}

func drawImageTopLeft(_ image: CGImage, in ctx: CGContext, rect: CGRect) {
  ctx.saveGState()
  ctx.translateBy(x: rect.minX, y: rect.maxY)
  ctx.scaleBy(x: 1, y: -1)
  ctx.draw(image, in: CGRect(origin: .zero, size: rect.size))
  ctx.restoreGState()
}

/// Draws text optically centered at `(centerX, centerY)`.
func drawTextAtCenter(
  _ string: String,
  in ctx: CGContext,
  center: CGPoint,
  font: NSFont,
  color: NSColor,
  kern: CGFloat = 0
) {
  let attrs: [NSAttributedString.Key: Any] = [
    .font: font,
    .foregroundColor: color,
    .kern: kern,
  ]
  let line = CTLineCreateWithAttributedString(NSAttributedString(string: string, attributes: attrs))
  var ascent: CGFloat = 0, descent: CGFloat = 0, leading: CGFloat = 0
  let width = CGFloat(CTLineGetTypographicBounds(line, &ascent, &descent, &leading))
  let baselineY = center.y + (ascent - descent) * 0.5

  ctx.saveGState()
  ctx.textMatrix = CGAffineTransform(scaleX: 1, y: -1)
  ctx.textPosition = CGPoint(x: center.x - width / 2, y: baselineY)
  CTLineDraw(line, ctx)
  ctx.restoreGState()
}

func drawCenteredText(
  _ string: String,
  in ctx: CGContext,
  centerX: CGFloat,
  topY: CGFloat,
  font: NSFont,
  color: NSColor,
  kern: CGFloat = 0
) {
  let attrs: [NSAttributedString.Key: Any] = [
    .font: font,
    .foregroundColor: color,
    .kern: kern,
  ]
  let line = CTLineCreateWithAttributedString(NSAttributedString(string: string, attributes: attrs))
  var ascent: CGFloat = 0, descent: CGFloat = 0, leading: CGFloat = 0
  let width = CGFloat(CTLineGetTypographicBounds(line, &ascent, &descent, &leading))

  ctx.saveGState()
  ctx.textMatrix = CGAffineTransform(scaleX: 1, y: -1)
  ctx.textPosition = CGPoint(x: centerX - width / 2, y: topY + ascent)
  CTLineDraw(line, ctx)
  ctx.restoreGState()
}

/// Draws a crisp vector heart at `center` so it never suffers bitmap emoji blur at 1x/2x.
func drawVectorHeart(in ctx: CGContext, center: CGPoint, size: CGFloat, color: CGColor) {
  let w = size
  let h = size * 0.90
  let x = center.x
  let top = center.y - h * 0.46
  let bottom = center.y + h * 0.54

  let p = CGMutablePath()
  p.move(to: CGPoint(x: x, y: bottom))
  p.addCurve(
    to: CGPoint(x: x - w * 0.50, y: top + h * 0.30),
    control1: CGPoint(x: x - w * 0.16, y: bottom - h * 0.18),
    control2: CGPoint(x: x - w * 0.50, y: top + h * 0.62)
  )
  p.addCurve(
    to: CGPoint(x: x, y: top + h * 0.22),
    control1: CGPoint(x: x - w * 0.50, y: top - h * 0.04),
    control2: CGPoint(x: x - w * 0.12, y: top - h * 0.04)
  )
  p.addCurve(
    to: CGPoint(x: x + w * 0.50, y: top + h * 0.30),
    control1: CGPoint(x: x + w * 0.12, y: top - h * 0.04),
    control2: CGPoint(x: x + w * 0.50, y: top - h * 0.04)
  )
  p.addCurve(
    to: CGPoint(x: x, y: bottom),
    control1: CGPoint(x: x + w * 0.50, y: top + h * 0.62),
    control2: CGPoint(x: x + w * 0.16, y: bottom - h * 0.18)
  )
  p.closeSubpath()

  ctx.saveGState()
  ctx.addPath(p)
  ctx.setFillColor(color)
  ctx.fillPath()
  ctx.restoreGState()
}

/// Renders `"Pinnace · Made with ❤️ by the Bitnil Team"` with a razor-sharp vector heart aligned to cap-height.
func drawBrandFooter(in ctx: CGContext, centerX: CGFloat, topY: CGFloat) {
  let baseFont = NSFont.systemFont(ofSize: 11.5, weight: .medium)
  let strongFont = NSFont.systemFont(ofSize: 11.5, weight: .semibold)
  let mutedColor = NSColor(srgbRed: 0.275, green: 0.365, blue: 0.455, alpha: 0.80)
  let strongColor = NSColor(srgbRed: 0.125, green: 0.215, blue: 0.315, alpha: 0.88)
  let dotColor = NSColor(srgbRed: 0.008, green: 0.518, blue: 0.780, alpha: 0.48)

  let leftPart = NSMutableAttributedString()
  leftPart.append(NSAttributedString(string: "Pinnace", attributes: [.font: strongFont, .foregroundColor: strongColor, .kern: 0.1]))
  leftPart.append(NSAttributedString(string: "  ·  ", attributes: [.font: strongFont, .foregroundColor: dotColor]))
  leftPart.append(NSAttributedString(string: "Made with ", attributes: [.font: baseFont, .foregroundColor: mutedColor, .kern: 0.1]))

  let rightPart = NSMutableAttributedString()
  rightPart.append(NSAttributedString(string: " by the ", attributes: [.font: baseFont, .foregroundColor: mutedColor, .kern: 0.1]))
  rightPart.append(NSAttributedString(string: "Bitnil Team", attributes: [.font: strongFont, .foregroundColor: strongColor, .kern: 0.1]))

  let leftLine = CTLineCreateWithAttributedString(leftPart)
  let rightLine = CTLineCreateWithAttributedString(rightPart)
  var asc1: CGFloat = 0, desc1: CGFloat = 0, lead1: CGFloat = 0
  var asc2: CGFloat = 0, desc2: CGFloat = 0, lead2: CGFloat = 0
  let wLeft = CGFloat(CTLineGetTypographicBounds(leftLine, &asc1, &desc1, &lead1))
  let wRight = CGFloat(CTLineGetTypographicBounds(rightLine, &asc2, &desc2, &lead2))

  let heartSlotW: CGFloat = 13.0
  let totalW = wLeft + heartSlotW + wRight
  let startX = centerX - totalW / 2
  let baselineY = topY + max(asc1, asc2)

  ctx.saveGState()
  ctx.textMatrix = CGAffineTransform(scaleX: 1, y: -1)
  ctx.textPosition = CGPoint(x: startX, y: baselineY)
  CTLineDraw(leftLine, ctx)

  ctx.textPosition = CGPoint(x: startX + wLeft + heartSlotW, y: baselineY)
  CTLineDraw(rightLine, ctx)
  ctx.restoreGState()

  let heartCenter = CGPoint(x: startX + wLeft + heartSlotW / 2, y: baselineY - baseFont.capHeight * 0.50)
  drawVectorHeart(in: ctx, center: heartCenter, size: 10.6, color: srgb(0xF43F5E, alpha: 0.92))
}

func roundedRectPath(_ rect: CGRect, radius: CGFloat) -> CGPath {
  CGPath(roundedRect: rect, cornerWidth: radius, cornerHeight: radius, transform: nil)
}

// MARK: - DMG Background Renderer

func renderDMGBackground(scale: CGFloat, appIcon: CGImage) -> CGImage {
  makeTopLeftBitmap(size: canvasSize, scale: scale) { ctx in
    let w = canvasSize.width
    let h = canvasSize.height

    // 1. Airy ocean-sky gradient matching pinnace.app's light hero theme.
    let baseGrad = CGGradient(
      colorsSpace: srgbSpace,
      colors: [
        srgb(0xC6E2F9),
        srgb(0xE0EFFB),
        srgb(0xF1F6FB),
        srgb(0xF6F9FC),
      ] as CFArray,
      locations: [0.0, 0.38, 0.78, 1.0]
    )!
    ctx.drawLinearGradient(baseGrad, start: CGPoint(x: w / 2, y: 0), end: CGPoint(x: w / 2, y: h), options: [])

    // 2. Zenith sky bloom & subtle warm horizon glow around the center conduit.
    ctx.saveGState()
    let skyGlow = CGGradient(
      colorsSpace: srgbSpace,
      colors: [srgb(0x7CC4FA, alpha: 0.34), srgb(0x7CC4FA, alpha: 0.0)] as CFArray,
      locations: [0.0, 1.0]
    )!
    ctx.drawRadialGradient(
      skyGlow,
      startCenter: CGPoint(x: w * 0.5, y: -40), startRadius: 10,
      endCenter: CGPoint(x: w * 0.5, y: -40), endRadius: 400,
      options: [.drawsAfterEndLocation]
    )

    let warmGlow = CGGradient(
      colorsSpace: srgbSpace,
      colors: [srgb(0xFF8A47, alpha: 0.08), srgb(0xFF8A47, alpha: 0.0)] as CFArray,
      locations: [0.0, 1.0]
    )!
    ctx.drawRadialGradient(
      warmGlow,
      startCenter: CGPoint(x: w * 0.5, y: leftSlotCenter.y), startRadius: 0,
      endCenter: CGPoint(x: w * 0.5, y: leftSlotCenter.y), endRadius: 190,
      options: [.drawsBeforeStartLocation, .drawsAfterEndLocation]
    )
    ctx.restoreGState()

    // 3. Gentle layered sea horizon curves along the bottom.
    ctx.saveGState()
    let wave1 = CGMutablePath()
    wave1.move(to: CGPoint(x: 0, y: 320))
    wave1.addCurve(
      to: CGPoint(x: w, y: 312),
      control1: CGPoint(x: w * 0.30, y: 298),
      control2: CGPoint(x: w * 0.72, y: 336)
    )
    wave1.addLine(to: CGPoint(x: w, y: h))
    wave1.addLine(to: CGPoint(x: 0, y: h))
    wave1.closeSubpath()
    ctx.addPath(wave1)
    ctx.setFillColor(srgb(0xDFECF8, alpha: 0.42))
    ctx.fillPath()

    let wave2 = CGMutablePath()
    wave2.move(to: CGPoint(x: 0, y: 350))
    wave2.addCurve(
      to: CGPoint(x: w, y: 354),
      control1: CGPoint(x: w * 0.36, y: 368),
      control2: CGPoint(x: w * 0.68, y: 334)
    )
    wave2.addLine(to: CGPoint(x: w, y: h))
    wave2.addLine(to: CGPoint(x: 0, y: h))
    wave2.closeSubpath()
    ctx.addPath(wave2)
    ctx.setFillColor(srgb(0xD2E5F6, alpha: 0.30))
    ctx.fillPath()
    ctx.restoreGState()

    // 4. Drifting twin-sail fleet in the sky periphery (from WelcomeIntro.swift / pinnace.app).
    struct BgBoat {
      let x: CGFloat
      let y: CGFloat
      let size: CGFloat
      let back: UInt32
      let front: UInt32
      let tilt: CGFloat
      let alpha: CGFloat
    }
    let fleet: [BgBoat] = [
      BgBoat(x: 52, y: 54, size: 30, back: 0xFF7A2F, front: 0xFFD166, tilt: -4, alpha: 0.24),
      BgBoat(x: 114, y: 28, size: 19, back: 0x3AA0FF, front: 0xA5DCFF, tilt: 3, alpha: 0.20),
      BgBoat(x: 550, y: 32, size: 21, back: 0x8B6CFF, front: 0xD9D0FF, tilt: -3, alpha: 0.19),
      BgBoat(x: 608, y: 60, size: 32, back: 0x19C3B1, front: 0xB6F3E0, tilt: 4, alpha: 0.24),
      BgBoat(x: 40, y: 314, size: 22, back: 0x5FD4FF, front: 0xBAE6FD, tilt: 2, alpha: 0.21),
      BgBoat(x: 618, y: 306, size: 24, back: 0xFFB020, front: 0xFFF0B3, tilt: -2, alpha: 0.20),
    ]
    for b in fleet {
      drawBoat(
        in: ctx,
        rect: CGRect(x: b.x - b.size / 2, y: b.y - b.size / 2, width: b.size, height: b.size * 520 / 490),
        backColor: srgb(b.back),
        frontColor: srgb(b.front),
        tiltDegrees: b.tilt,
        opacity: b.alpha
      )
    }

    // 5. Header lockup: real Pinnace AppIcon badge + "Pinnace" brand wordmark.
    let titleFont = NSFont.systemFont(ofSize: 20.5, weight: .bold)
    let titleAttrs: [NSAttributedString.Key: Any] = [
      .font: titleFont,
      .foregroundColor: NSColor(srgbRed: 0.043, green: 0.106, blue: 0.180, alpha: 1.0),
      .kern: -0.45,
    ]
    let titleLine = CTLineCreateWithAttributedString(NSAttributedString(string: productName, attributes: titleAttrs))
    var tAsc: CGFloat = 0, tDesc: CGFloat = 0, tLead: CGFloat = 0
    let titleWidth = CGFloat(CTLineGetTypographicBounds(titleLine, &tAsc, &tDesc, &tLead))
    let badgeSize: CGFloat = 26
    let lockupGap: CGFloat = 8.5
    let totalHeaderW = badgeSize + lockupGap + titleWidth
    let headerStartX = (w - totalHeaderW) / 2
    let headerTopY: CGFloat = 38

    let miniRect = CGRect(x: headerStartX, y: headerTopY - 1, width: badgeSize, height: badgeSize)
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: 4), blur: 9, color: srgb(0x0B1B2E, alpha: 0.22))
    drawImageTopLeft(appIcon, in: ctx, rect: miniRect)
    ctx.restoreGState()

    ctx.saveGState()
    ctx.textMatrix = CGAffineTransform(scaleX: 1, y: -1)
    ctx.textPosition = CGPoint(x: headerStartX + badgeSize + lockupGap, y: headerTopY + tAsc + 0.5)
    CTLineDraw(titleLine, ctx)
    ctx.restoreGState()

    // 6. Symmetric frosted Liquid Glass drop pedestals framing the real Finder icons & labels.
    let cardSize = CGSize(width: 168, height: 188)
    let cardTopY: CGFloat = 120
    for center in [leftSlotCenter, rightSlotCenter] {
      let cardRect = CGRect(
        x: center.x - cardSize.width / 2,
        y: cardTopY,
        width: cardSize.width,
        height: cardSize.height
      )
      let cardPath = roundedRectPath(cardRect, radius: 28)

      ctx.saveGState()
      ctx.setShadow(offset: CGSize(width: 0, height: 14), blur: 30, color: srgb(0x0D2A45, alpha: 0.085))
      ctx.addPath(cardPath)
      ctx.setFillColor(srgb(0xFFFFFF, alpha: 0.68))
      ctx.fillPath()
      ctx.restoreGState()

      ctx.saveGState()
      ctx.addPath(cardPath)
      ctx.clip()
      let cardGrad = CGGradient(
        colorsSpace: srgbSpace,
        colors: [srgb(0xFFFFFF, alpha: 0.84), srgb(0xF3F8FD, alpha: 0.50)] as CFArray,
        locations: [0.0, 1.0]
      )!
      ctx.drawLinearGradient(
        cardGrad,
        start: CGPoint(x: cardRect.midX, y: cardRect.minY),
        end: CGPoint(x: cardRect.midX, y: cardRect.maxY),
        options: []
      )
      ctx.restoreGState()

      ctx.saveGState()
      ctx.addPath(roundedRectPath(cardRect.insetBy(dx: 0.5, dy: 0.5), radius: 27.5))
      ctx.setStrokeColor(srgb(0xFFFFFF, alpha: 0.94))
      ctx.setLineWidth(1.0)
      ctx.strokePath()

      ctx.addPath(roundedRectPath(cardRect, radius: 28))
      ctx.setStrokeColor(srgb(0x0B1B2E, alpha: 0.055))
      ctx.setLineWidth(1.0)
      ctx.strokePath()
      ctx.restoreGState()
    }

    // 7. Sleek horizontal directional arrow + parallel multilingual "Drag" cascade above & below it.
    let midX = w / 2
    let arrowY = leftSlotCenter.y
    let shaftHalf: CGFloat = 44

    // Soft glow under the orange horizontal arrow shaft
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: 3), blur: 10, color: srgb(0xFF7A2F, alpha: 0.36))
    ctx.setStrokeColor(srgb(0xFF7A2F))
    ctx.setLineWidth(2.8)
    ctx.setLineCap(.round)
    ctx.setLineJoin(.round)
    ctx.move(to: CGPoint(x: midX - shaftHalf, y: arrowY))
    ctx.addLine(to: CGPoint(x: midX + shaftHalf, y: arrowY))
    ctx.move(to: CGPoint(x: midX + shaftHalf - 8.5, y: arrowY - 6.5))
    ctx.addLine(to: CGPoint(x: midX + shaftHalf + 1.0, y: arrowY))
    ctx.addLine(to: CGPoint(x: midX + shaftHalf - 8.5, y: arrowY + 6.5))
    ctx.strokePath()
    ctx.restoreGState()

    // Parallel horizontal multilingual tiers radiating symmetrically above & below the arrow
    struct ParallelCue {
      let dy: CGFloat
      let text: String
      let size: CGFloat
      let weight: NSFont.Weight
      let alpha: CGFloat
      let kern: CGFloat
    }
    let parallelStack: [ParallelCue] = [
      // Closest pair hugging the arrow: English & Chinese
      ParallelCue(dy: -19, text: "Drag", size: 13.0, weight: .semibold, alpha: 0.90, kern: 0.15),
      ParallelCue(dy: +19, text: "拖过去", size: 12.5, weight: .semibold, alpha: 0.90, kern: 0.40),

      // Tier 2: Japanese & Traditional Chinese
      ParallelCue(dy: -38, text: "ドラッグ", size: 11.2, weight: .medium, alpha: 0.62, kern: 0.25),
      ParallelCue(dy: +38, text: "拖過去", size: 11.2, weight: .medium, alpha: 0.62, kern: 0.40),

      // Tier 3: Russian & Turkish (completing all 6 shipped Pinnace locales)
      ParallelCue(dy: -56, text: "Перетащите", size: 10.6, weight: .medium, alpha: 0.44, kern: 0.10),
      ParallelCue(dy: +56, text: "Sürükle", size: 10.8, weight: .medium, alpha: 0.44, kern: 0.15),

      // Tier 4: Korean & French
      ParallelCue(dy: -73, text: "드래그", size: 10.2, weight: .medium, alpha: 0.28, kern: 0.20),
      ParallelCue(dy: +73, text: "Glisser", size: 10.2, weight: .medium, alpha: 0.28, kern: 0.15),

      // Tier 5: German & Spanish
      ParallelCue(dy: -89, text: "Ziehen", size: 9.8, weight: .medium, alpha: 0.17, kern: 0.15),
      ParallelCue(dy: +89, text: "Arrastra", size: 9.8, weight: .medium, alpha: 0.17, kern: 0.15),
    ]

    for item in parallelStack {
      let color = NSColor(srgbRed: 0.090, green: 0.185, blue: 0.290, alpha: item.alpha)
      drawTextAtCenter(
        item.text,
        in: ctx,
        center: CGPoint(x: midX, y: arrowY + item.dy),
        font: NSFont.systemFont(ofSize: item.size, weight: item.weight),
        color: color,
        kern: item.kern
      )
    }

    // 8. Bottom brand sign-off: "Pinnace · Made with ❤️ by the Bitnil Team".
    drawBrandFooter(in: ctx, centerX: w / 2, topY: 350)
  }
}

// MARK: - macOS Grid Volume Icon Renderer (`824 / 1024` Inset + Exact Squircle Alpha Shadow)

func loadSourceAppIcon() -> CGImage {
  let candidates = [
    hostRoot.deletingLastPathComponent().appendingPathComponent("Design/AppIcons/Previews/Pinnace-Sail-1024.png"),
    hostRoot.appendingPathComponent(".github/icon.png"),
  ]
  for url in candidates where FileManager.default.fileExists(atPath: url.path) {
    if let src = CGImageSourceCreateWithURL(url as CFURL, nil),
       let img = CGImageSourceCreateImageAtIndex(src, 0, nil) {
      return img
    }
  }
  fatalError("Could not locate Pinnace icon PNG")
}

func renderVolumeIconMaster(from appIcon: CGImage, pixelSize: Int) -> CGImage {
  let s = CGFloat(pixelSize)
  let ctx = CGContext(
    data: nil,
    width: pixelSize,
    height: pixelSize,
    bitsPerComponent: 8,
    bytesPerRow: 0,
    space: srgbSpace,
    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
  )!
  ctx.interpolationQuality = .high
  ctx.setAllowsAntialiasing(true)
  ctx.setShouldAntialias(true)

  let body = s * (824.0 / 1024.0)
  let margin = (s - body) / 2.0
  let yOffset = s * (6.0 / 1024.0)
  let targetRect = CGRect(x: margin, y: margin + yOffset, width: body, height: body)

  ctx.saveGState()
  ctx.setShadow(
    offset: CGSize(width: 0, height: -s * (11.0 / 1024.0)),
    blur: s * (26.0 / 1024.0),
    color: srgb(0x000000, alpha: 0.32)
  )
  ctx.draw(appIcon, in: targetRect)
  ctx.restoreGState()

  return ctx.makeImage()!
}

// MARK: - Realistic Finder Window Composite Preview (For Design Verification Only)

func drawSimulatedMacApplicationsFolder(in ctx: CGContext, center: CGPoint, size: CGFloat) {
  let w = size * 0.84
  let h = size * 0.68
  let x = center.x - w / 2
  let y = center.y - h / 2 + 3

  ctx.saveGState()
  ctx.setShadow(offset: CGSize(width: 0, height: 6), blur: 14, color: srgb(0x0B4F8A, alpha: 0.24))
  let tab = CGMutablePath()
  tab.move(to: CGPoint(x: x + 8, y: y))
  tab.addLine(to: CGPoint(x: x + w * 0.36, y: y))
  tab.addLine(to: CGPoint(x: x + w * 0.43, y: y + 9))
  tab.addLine(to: CGPoint(x: x + w - 8, y: y + 9))
  tab.addArc(tangent1End: CGPoint(x: x + w, y: y + 9), tangent2End: CGPoint(x: x + w, y: y + 19), radius: 9)
  tab.addLine(to: CGPoint(x: x + w, y: y + h - 9))
  tab.addArc(tangent1End: CGPoint(x: x + w, y: y + h), tangent2End: CGPoint(x: x + w - 9, y: y + h), radius: 9)
  tab.addLine(to: CGPoint(x: x + 9, y: y + h))
  tab.addArc(tangent1End: CGPoint(x: x, y: y + h), tangent2End: CGPoint(x: x, y: y + h - 9), radius: 9)
  tab.addLine(to: CGPoint(x: x, y: y + 8))
  tab.addArc(tangent1End: CGPoint(x: x, y: y), tangent2End: CGPoint(x: x + 8, y: y), radius: 8)
  tab.closeSubpath()
  ctx.addPath(tab)
  ctx.setFillColor(srgb(0x369CF5))
  ctx.fillPath()
  ctx.restoreGState()

  let frontRect = CGRect(x: x, y: y + 12, width: w, height: h - 12)
  let frontPath = roundedRectPath(frontRect, radius: 10)
  ctx.saveGState()
  ctx.addPath(frontPath)
  ctx.clip()
  let fgGrad = CGGradient(
    colorsSpace: srgbSpace,
    colors: [srgb(0x7AD0FF), srgb(0x45AEFB)] as CFArray,
    locations: [0.0, 1.0]
  )!
  ctx.drawLinearGradient(
    fgGrad,
    start: CGPoint(x: frontRect.midX, y: frontRect.minY),
    end: CGPoint(x: frontRect.midX, y: frontRect.maxY),
    options: []
  )
  ctx.restoreGState()

  let cx = frontRect.midX
  let cy = frontRect.midY + 1
  ctx.saveGState()
  ctx.setStrokeColor(srgb(0x197AD6, alpha: 0.55))
  ctx.setLineWidth(3.0)
  ctx.setLineCap(.round)
  ctx.move(to: CGPoint(x: cx + 2, y: cy - 12))
  ctx.addLine(to: CGPoint(x: cx - 10, y: cy + 10))
  ctx.move(to: CGPoint(x: cx - 2, y: cy - 12))
  ctx.addLine(to: CGPoint(x: cx + 10, y: cy + 10))
  ctx.move(to: CGPoint(x: cx - 11, y: cy + 4))
  ctx.addLine(to: CGPoint(x: cx + 11, y: cy + 4))
  ctx.strokePath()
  ctx.restoreGState()
}

func renderFinderPreview(bg2x: CGImage, appIcon: CGImage) -> CGImage {
  let titleBarH: CGFloat = 38
  let winW = canvasSize.width
  let winH = canvasSize.height + titleBarH
  let pad: CGFloat = 36
  let totalSize = CGSize(width: winW + pad * 2, height: winH + pad * 2)

  return makeTopLeftBitmap(size: totalSize, scale: 2.0) { ctx in
    ctx.setFillColor(srgb(0xDCE5EF))
    ctx.fill(CGRect(origin: .zero, size: totalSize))

    let winRect = CGRect(x: pad, y: pad, width: winW, height: winH)
    let winPath = roundedRectPath(winRect, radius: 12)

    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: 18), blur: 40, color: srgb(0x0B1B2E, alpha: 0.22))
    ctx.addPath(winPath)
    ctx.setFillColor(srgb(0xF4F5F7))
    ctx.fillPath()
    ctx.restoreGState()

    ctx.saveGState()
    ctx.addPath(winPath)
    ctx.clip()

    let tbRect = CGRect(x: pad, y: pad, width: winW, height: titleBarH)
    ctx.setFillColor(srgb(0xF6F7F9))
    ctx.fill(tbRect)

    let trafficColors: [UInt32] = [0xFF5F57, 0xFEBC2E, 0x28C840]
    for (i, hex) in trafficColors.enumerated() {
      let cx = pad + 20 + CGFloat(i) * 20
      let cy = pad + titleBarH / 2
      ctx.setFillColor(srgb(hex))
      ctx.fillEllipse(in: CGRect(x: cx - 6, y: cy - 6, width: 12, height: 12))
    }
    drawCenteredText(
      productName,
      in: ctx,
      centerX: pad + winW / 2,
      topY: pad + 11,
      font: NSFont.systemFont(ofSize: 13, weight: .semibold),
      color: NSColor(srgbRed: 0.15, green: 0.17, blue: 0.20, alpha: 0.88)
    )

    let contentRect = CGRect(x: pad, y: pad + titleBarH, width: winW, height: canvasSize.height)
    drawImageTopLeft(bg2x, in: ctx, rect: contentRect)

    ctx.setFillColor(srgb(0x000000, alpha: 0.07))
    ctx.fill(CGRect(x: pad, y: pad + titleBarH - 0.5, width: winW, height: 0.5))

    let iconVisual = finderIconSize * 0.81
    let leftIconRect = CGRect(
      x: contentRect.minX + leftSlotCenter.x - iconVisual / 2,
      y: contentRect.minY + leftSlotCenter.y - iconVisual / 2,
      width: iconVisual,
      height: iconVisual
    )
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: 6), blur: 14, color: srgb(0x000000, alpha: 0.28))
    drawImageTopLeft(appIcon, in: ctx, rect: leftIconRect)
    ctx.restoreGState()

    drawSimulatedMacApplicationsFolder(
      in: ctx,
      center: CGPoint(x: contentRect.minX + rightSlotCenter.x, y: contentRect.minY + rightSlotCenter.y),
      size: finderIconSize
    )

    let labelFont = NSFont.systemFont(ofSize: 13, weight: .medium)
    let labelColor = NSColor(srgbRed: 0.08, green: 0.11, blue: 0.16, alpha: 0.96)
    drawCenteredText(
      "PinnaceHost",
      in: ctx,
      centerX: contentRect.minX + leftSlotCenter.x,
      topY: contentRect.minY + leftSlotCenter.y + finderIconSize / 2 + 3,
      font: labelFont,
      color: labelColor
    )
    drawCenteredText(
      "Applications",
      in: ctx,
      centerX: contentRect.minX + rightSlotCenter.x,
      topY: contentRect.minY + rightSlotCenter.y + finderIconSize / 2 + 3,
      font: labelFont,
      color: labelColor
    )

    ctx.restoreGState()
  }
}

// MARK: - File Writing & CLI

func writePNG(_ image: CGImage, to url: URL, dpi: CGFloat = 72.0) throws {
  let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil)!
  let props: [CFString: Any] = [
    kCGImagePropertyDPIWidth: dpi,
    kCGImagePropertyDPIHeight: dpi,
  ]
  CGImageDestinationAddImage(dest, image, props as CFDictionary)
  guard CGImageDestinationFinalize(dest) else {
    throw NSError(domain: "DMGAssets", code: 1, userInfo: [NSLocalizedDescriptionKey: "Failed writing \(url.path)"])
  }
}

func writeICNS(from appIcon: CGImage, to url: URL) throws {
  let chunks: [(tag: String, px: Int, dpi: CGFloat)] = [
    ("icp4", 16, 72),
    ("ic11", 32, 144),
    ("icp5", 32, 72),
    ("ic12", 64, 144),
    ("ic07", 128, 72),
    ("ic13", 256, 144),
    ("ic08", 256, 72),
    ("ic14", 512, 144),
    ("ic09", 512, 72),
    ("ic10", 1024, 144),
  ]

  var body = Data()
  for chunk in chunks {
    let img = renderVolumeIconMaster(from: appIcon, pixelSize: chunk.px)
    let pngData = NSMutableData()
    let dest = CGImageDestinationCreateWithData(pngData, UTType.png.identifier as CFString, 1, nil)!
    let props: [CFString: Any] = [kCGImagePropertyDPIWidth: chunk.dpi, kCGImagePropertyDPIHeight: chunk.dpi]
    CGImageDestinationAddImage(dest, img, props as CFDictionary)
    guard CGImageDestinationFinalize(dest) else {
      throw NSError(domain: "DMGAssets", code: 2, userInfo: [NSLocalizedDescriptionKey: "Failed encoding \(chunk.tag)"])
    }
    let chunkLen = UInt32(8 + pngData.length).bigEndian
    body.append(contentsOf: chunk.tag.utf8)
    withUnsafeBytes(of: chunkLen) { body.append(contentsOf: $0) }
    body.append(pngData as Data)
  }

  var fileData = Data()
  fileData.append(contentsOf: "icns".utf8)
  let totalLen = UInt32(8 + body.count).bigEndian
  withUnsafeBytes(of: totalLen) { fileData.append(contentsOf: $0) }
  fileData.append(body)
  try fileData.write(to: url, options: .atomic)
}

func run(_ executable: String, _ args: [String]) throws {
  let proc = Process()
  proc.executableURL = URL(fileURLWithPath: executable)
  proc.arguments = args
  try proc.run()
  proc.waitUntilExit()
  guard proc.terminationStatus == 0 else {
    throw NSError(
      domain: "DMGAssets",
      code: Int(proc.terminationStatus),
      userInfo: [NSLocalizedDescriptionKey: "\(executable) failed with code \(proc.terminationStatus)"]
    )
  }
}

try FileManager.default.createDirectory(at: dmgDir, withIntermediateDirectories: true)
let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("pinnace-dmg-\(UUID().uuidString)")
try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
defer { try? FileManager.default.removeItem(at: tempDir) }

let appIcon = loadSourceAppIcon()
let bg1x = renderDMGBackground(scale: 1.0, appIcon: appIcon)
let bg2x = renderDMGBackground(scale: 2.0, appIcon: appIcon)
let png1x = tempDir.appendingPathComponent("background.png")
let png2x = tempDir.appendingPathComponent("background@2x.png")
try writePNG(bg1x, to: png1x, dpi: 72.0)
try writePNG(bg2x, to: png2x, dpi: 144.0)

let outTiff = dmgDir.appendingPathComponent("background.tiff")
try? FileManager.default.removeItem(at: outTiff)
try run("/usr/bin/tiffutil", ["-cathidpicheck", png1x.path, png2x.path, "-out", outTiff.path])

let outIcns = dmgDir.appendingPathComponent("VolumeIcon.icns")
try writeICNS(from: appIcon, to: outIcns)

let args = CommandLine.arguments
if let idx = args.firstIndex(of: "--preview"), idx + 1 < args.count {
  let previewURL = URL(fileURLWithPath: args[idx + 1])
  let previewImg = renderFinderPreview(bg2x: bg2x, appIcon: appIcon)
  try writePNG(previewImg, to: previewURL, dpi: 144.0)
}

print("Generated \(outTiff.path) and \(outIcns.path)")
