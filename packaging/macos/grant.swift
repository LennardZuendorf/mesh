import AppKit
import CoreGraphics
import Darwin
import Foundation

private enum GrantError: String, Error {
    case cancelled
    case humanAction = "human_action"
    case invalidGrant = "invalid_grant"
    case grantChanged = "grant_changed"
    case unavailable
}

private struct Grant: Codable {
    let version: Int
    let path: String
    let device: UInt64
    let inode: UInt64
    let bookmark: Data
}

private struct Identity: Encodable {
    let version = 1
    let path: String
    let device: UInt64
    let inode: UInt64
}

private struct Failure: Encodable {
    let error: String
}

private func emit<T: Encodable>(_ value: T) throws {
    let data = try JSONEncoder().encode(value)
    try FileHandle.standardOutput.write(contentsOf: data)
    try FileHandle.standardOutput.write(contentsOf: Data([10]))
}

private func openRoot(_ url: URL) throws -> (Identity, Int32) {
    guard url.isFileURL,
        let canonicalPath = url.withUnsafeFileSystemRepresentation({ path in realpath(path, nil) })
    else {
        throw GrantError.grantChanged
    }
    defer { free(canonicalPath) }
    guard let canonical = String(validatingUTF8: canonicalPath),
        canonical == url.standardizedFileURL.path
    else {
        throw GrantError.grantChanged
    }
    let fd = open(canonicalPath, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
    guard fd >= 0 else { throw GrantError.grantChanged }
    var metadata = stat()
    guard fstat(fd, &metadata) == 0 else {
        close(fd)
        throw GrantError.grantChanged
    }
    return (
        Identity(
            path: canonical,
            device: UInt64(UInt32(bitPattern: metadata.st_dev)),
            inode: UInt64(metadata.st_ino)
        ),
        fd
    )
}

@MainActor private func pick() throws {
    guard isatty(STDIN_FILENO) == 1, CGSessionCopyCurrentDictionary() != nil else {
        throw GrantError.humanAction
    }
    NSApplication.shared.setActivationPolicy(.accessory)
    let panel = NSOpenPanel()
    panel.canChooseFiles = false
    panel.canChooseDirectories = true
    panel.allowsMultipleSelection = false
    panel.resolvesAliases = false
    panel.message = "Select the folder Mesh may open."
    guard panel.runModal() == .OK, let url = panel.url else {
        throw GrantError.cancelled
    }
    let (identity, fd) = try openRoot(url)
    defer { close(fd) }
    let bookmark = try url.bookmarkData(
        options: .withSecurityScope, includingResourceValuesForKeys: nil, relativeTo: nil
    )
    try emit(Grant(
        version: identity.version,
        path: identity.path,
        device: identity.device,
        inode: identity.inode,
        bookmark: bookmark
    ))
}

private func resolve(_ data: Data, withRoot: (Identity, Int32) throws -> Void) throws {
    guard let grant = try? JSONDecoder().decode(Grant.self, from: data),
        grant.version == 1,
        grant.path.hasPrefix("/"),
        !grant.bookmark.isEmpty
    else {
        throw GrantError.invalidGrant
    }
    var stale = false
    guard let url = try? URL(
        resolvingBookmarkData: grant.bookmark,
        options: [.withSecurityScope, .withoutUI, .withoutMounting],
        relativeTo: nil,
        bookmarkDataIsStale: &stale
    ), !stale, url.startAccessingSecurityScopedResource()
    else {
        throw GrantError.grantChanged
    }
    defer { url.stopAccessingSecurityScopedResource() }
    let (identity, fd) = try openRoot(url)
    defer { close(fd) }
    guard grant.path == identity.path, grant.device == identity.device, grant.inode == identity.inode
    else {
        throw GrantError.grantChanged
    }
    try withRoot(identity, fd)
}

private let maximumGrantBytes = 256 * 1024

private func readExact(_ size: Int) throws -> Data {
    var data = Data()
    while data.count < size {
        guard let bytes = try FileHandle.standardInput.read(upToCount: size - data.count),
            !bytes.isEmpty
        else {
            throw GrantError.invalidGrant
        }
        data.append(bytes)
    }
    return data
}

private func handoff() throws {
    let bundle = Bundle.main
    guard
        let pinURL = bundle.url(forResource: "daemon-cdhash", withExtension: nil),
        let pin = try? String(contentsOf: pinURL, encoding: .utf8),
        pin.utf8.count == 41,
        pin.hasSuffix("\n")
    else {
        throw GrantError.invalidGrant
    }
    let daemon = bundle.bundleURL.deletingLastPathComponent()
        .appendingPathComponent("../MacOS/meshed-daemon").standardizedFileURL.path
    guard mesh_parent_matches(daemon, String(pin.dropLast())) == 1 else {
        throw GrantError.invalidGrant
    }
    // The local adapter owns both ends of a private AF_UNIX stream socket.
    // The worker never receives this socket or the resulting folder handle.
    let header = try readExact(4)
    let size = header.reduce(0) { ($0 << 8) | Int($1) }
    guard (1...maximumGrantBytes).contains(size) else { throw GrantError.invalidGrant }
    try resolve(readExact(size)) { _, fd in
        guard mesh_send_directory(STDIN_FILENO, fd) == 0 else { throw GrantError.unavailable }
        // Keep the scope active for as long as the owner keeps its socket open.
        // Unexpected bytes end the lease too.
        _ = try FileHandle.standardInput.read(upToCount: 1)
    }
}

@main private struct MeshGrant {
    @MainActor static func main() {
        do {
            switch Array(CommandLine.arguments.dropFirst()) {
            case ["pick"]:
                try pick()
            case ["resolve"]:
                var data = Data()
                while let bytes = try FileHandle.standardInput.read(upToCount: 8192), !bytes.isEmpty {
                    guard bytes.count <= maximumGrantBytes - data.count else { throw GrantError.invalidGrant }
                    data.append(bytes)
                }
                try resolve(data) { identity, _ in try emit(identity) }
            case ["handoff"]:
                try handoff()
            default:
                throw GrantError.invalidGrant
            }
        } catch {
            try? emit(Failure(error: (error as? GrantError ?? .unavailable).rawValue))
            exit(1)
        }
    }
}
