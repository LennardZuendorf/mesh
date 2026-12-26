// Run `swift crates/meshed-menu-bar/icons/render.swift` on macOS after editing the menu bar SVGs.
// Mesh.icns and the other icons come ready-made from the icon set.
import AppKit

let icons = URL(fileURLWithPath: #filePath).deletingLastPathComponent()

func render(_ name: String, pixels: Int, to output: URL) throws {
    // An explicit bitmap context keeps vector rendering independent of the display scale.
    guard let image = NSImage(contentsOf: icons.appendingPathComponent(name)),
          let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels,
                                        bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
                                        isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0),
          let context = NSGraphicsContext(bitmapImageRep: bitmap)
    else { throw CocoaError(.fileReadCorruptFile) }
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = context
    image.draw(in: CGRect(x: 0, y: 0, width: pixels, height: pixels))
    NSGraphicsContext.restoreGraphicsState()
    guard let png = bitmap.representation(using: .png, properties: [:]) else {
        throw CocoaError(.fileWriteUnknown)
    }
    try png.write(to: output, options: .atomic)
}

do {
    for name in ["mesh", "mesh-attention"] {
        try render("\(name).svg", pixels: 88, to: icons.appendingPathComponent("\(name).png"))
    }
} catch {
    fputs("Icon generation failed: \(error)\n", stderr)
    exit(1)
}
