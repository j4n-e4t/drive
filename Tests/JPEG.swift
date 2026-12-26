import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

private struct Library: AssetSource {
    let image: URL
    func assetIDs() async throws -> [String] { ["live"] }
    func originals(of assetID: String) async throws -> AssetOriginals {
        AssetOriginals(createdAt: nil, files: [("IMG_1.HEIC", Int64(try Data(contentsOf: image).count)), ("IMG_1.MOV", 5)])
    }
    func export(assetID: String, to directory: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> ExportedAsset {
        let photo = directory.appending(path: "0"), movie = directory.appending(path: "1")
        try FileManager.default.copyItem(at: image, to: photo)
        try Data("movie".utf8).write(to: movie)
        return ExportedAsset(createdAt: nil, files: [.init(url: photo, originalFilename: "IMG_1.HEIC"),
                                                     .init(url: movie, originalFilename: "IMG_1.MOV")])
    }
}

private actor Remote: RemoteStore {
    var files = [String: Data]()
    var uploads = 0
    func checkConnection() async throws {}
    func size(of path: String) async throws -> Int64? { files[path].map { Int64($0.count) } }
    func createDirectory(_ path: String) async throws {}
    func contents(of folder: String) async throws -> [RemoteItem]? {
        if folder == "Fotos" { return [RemoteItem(name: "Undated", folder: true, size: nil)] }
        return files.map { RemoteItem(name: ($0.key as NSString).lastPathComponent, folder: false, size: Int64($0.value.count)) }
    }
    func upload(_ file: URL, to path: String, modifiedAt: Date?, progress: @escaping @Sendable (Double) -> Void) async throws {
        uploads += 1
        files[path] = try Data(contentsOf: file)
    }
    func set(_ data: Data?, at path: String) { files[path] = data }
}

func checkJPEG() async throws {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }

    let space = CGColorSpace(name: CGColorSpace.displayP3)!
    let context = CGContext(data: nil, width: 320, height: 200, bitsPerComponent: 8, bytesPerRow: 0, space: space,
                            bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    context.setFillColor(CGColor(colorSpace: space, components: [0.9, 0.3, 0.1, 1])!)
    context.fill(CGRect(x: 0, y: 0, width: 200, height: 120))
    let heic = dir.appending(path: "photo.heic")
    let output = CGImageDestinationCreateWithURL(heic as CFURL, UTType.heic.identifier as CFString, 1, nil)!
    CGImageDestinationAddImage(output, context.makeImage()!, [
        kCGImagePropertyOrientation: 6,
        kCGImagePropertyExifDictionary: [kCGImagePropertyExifDateTimeOriginal: "2024:06:10 08:00:00"],
        kCGImagePropertyGPSDictionary: [kCGImagePropertyGPSLatitude: 50.9, kCGImagePropertyGPSLatitudeRef: "N"]
    ] as CFDictionary)
    precondition(CGImageDestinationFinalize(output))

    precondition(SyncJPEG.name(for: "IMG_1.HEIC") == "IMG_1.jpg" && SyncJPEG.name(for: "a.b.heif") == "a.b.jpg")
    precondition(SyncJPEG.name(for: "IMG_1.MOV") == nil && SyncJPEG.name(for: "IMG_1.DNG") == nil)

    let library = Library(image: heic), remote = Remote()
    let database = dir.appending(path: "index.sqlite")
    func sync(converting: Bool) async throws -> [String] {
        try SyncIndex.clearHistory(at: database)
        let index = try SyncIndex(url: database)
        try await SyncEngine(source: library, remote: remote, index: index, folder: "Fotos",
                             temporaryDirectory: dir.appending(path: "work"), convertsHEIC: converting).run {
            if case .failed(let failure) = $0 { fatalError(failure.reason) }
        }
        return try await index.remotePaths(for: "live")!
    }
    func rebuild() async throws -> SyncRebuild.Result {
        try await SyncRebuild(source: library, remote: remote, index: SyncIndex(url: database), folder: "Fotos").run { _ in }
    }

    let paths = try await sync(converting: true)
    var files = await remote.files
    precondition(paths[0].hasSuffix(".jpg") && paths[1].hasSuffix(".MOV") && files.count == 2)
    precondition(files[paths[1]] == Data("movie".utf8))
    let source = CGImageSourceCreateWithData(files[paths[0]]! as CFData, nil)!
    precondition(CGImageSourceGetType(source) as String? == UTType.jpeg.identifier)
    let info = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as! [CFString: Any]
    let exif = info[kCGImagePropertyExifDictionary] as! [CFString: Any]
    let gps = info[kCGImagePropertyGPSDictionary] as! [CFString: Any]
    precondition(info[kCGImagePropertyPixelWidth] as? Int == 320 && info[kCGImagePropertyPixelHeight] as? Int == 200)
    precondition(info[kCGImagePropertyOrientation] as? Int == 6)
    precondition(info[kCGImagePropertyProfileName] as? String == "Display P3")
    precondition(exif[kCGImagePropertyExifDateTimeOriginal] as? String == "2024:06:10 08:00:00")
    precondition(abs((gps[kCGImagePropertyGPSLatitude] as! Double) - 50.9) < 0.001)

    // Another macOS version may have produced another size. It is still the backup.
    await remote.set(files[paths[0]]! + Data([0]), at: paths[0])
    let again = try await sync(converting: true)
    var uploads = await remote.uploads
    precondition(again == paths && uploads == 2)
    let rebuilt = try await rebuild()
    precondition(rebuilt == .init(total: 1, matched: 1, unverified: 0))
    await remote.set(nil, at: paths[1])
    let half = try await rebuild()
    precondition(half == .init(total: 1, matched: 0, unverified: 1))

    // Originals from before the option was on get no JPEG next to them.
    for path in paths { await remote.set(nil, at: path) }
    let originals = try await sync(converting: false)
    let kept = try await sync(converting: true)
    files = await remote.files
    uploads = await remote.uploads
    precondition(originals[0].hasSuffix(".HEIC") && kept == originals && files.count == 2 && uploads == 4)
    let unchanged = try Data(contentsOf: heic)
    precondition(files[originals[0]] == unchanged)

    // An unreadable photo is an error, never an empty JPEG.
    let broken = dir.appending(path: "broken")
    try Data("nope".utf8).write(to: broken)
    rejects { try SyncJPEG.convert(broken, to: dir.appending(path: "out.jpg"), name: "broken.HEIC") }
    print("HEIC conversion checks passed")
}
