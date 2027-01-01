// Run `swift crates/meshed-menu-bar/icons/render.swift` on macOS after editing the SVGs.
// Pass `--tray-only` to regenerate the menu bar templates without rebuilding the app icon.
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

func appIconSource(pixels: Int) -> String {
    switch pixels {
    case 16, 32: return "app-icon-small.svg"
    case 512: return "icon-512.png"
    default: return "../ui/icon.svg"
    }
}

func renderAppIcon() throws {
    let iconset = FileManager.default.temporaryDirectory.appendingPathComponent("Mesh-\(UUID()).iconset")
    try FileManager.default.createDirectory(at: iconset, withIntermediateDirectories: false)
    defer { try? FileManager.default.removeItem(at: iconset) }
    for size in [16, 32, 128, 256, 512] {
        for scale in [1, 2] {
            let suffix = scale == 1 ? "" : "@2x"
            let file = iconset.appendingPathComponent("icon_\(size)x\(size)\(suffix).png")
            let pixels = size * scale
            try render(appIconSource(pixels: pixels), pixels: pixels, to: file)
        }
    }
    let tool = Process()
    tool.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
    tool.arguments = ["-c", "icns", iconset.path, "-o", icons.appendingPathComponent("Mesh.icns").path]
    try tool.run()
    tool.waitUntilExit()
    guard tool.terminationStatus == 0 else { throw CocoaError(.fileWriteUnknown) }
}

do {
    if !CommandLine.arguments.dropFirst().elementsEqual(["--tray-only"]) {
        try renderAppIcon()
    }
    for name in ["mesh", "mesh-attention"] {
        try render("\(name).svg", pixels: 88, to: icons.appendingPathComponent("\(name).png"))
    }
} catch {
    fputs("Icon generation failed: \(error)\n", stderr)
    exit(1)
}
