import Foundation
import ImageIO
import UniformTypeIdentifiers

/// Optional conversion of HEIC photos before the upload.
enum SyncJPEG {
    struct ConversionError: LocalizedError {
        let name: String
        var errorDescription: String? { "\(name) could not be converted to JPEG." }
    }

    /// The JPEG name for a HEIC photo, or nil for any other file.
    static func name(for filename: String) -> String? {
        let name = filename as NSString
        guard ["heic", "heif"].contains(name.pathExtension.lowercased()) else { return nil }
        return name.deletingPathExtension + ".jpg"
    }

    /// Keeps size, orientation, colour profile, capture metadata and the HDR gain map.
    static func convert(_ source: URL, to target: URL, name: String) throws {
        try autoreleasepool {
            let options: [CFString: Any] = [
                kCGImageDestinationLossyCompressionQuality: 0.9,
                kCGImageDestinationPreserveGainMap: true
            ]
            guard let image = CGImageSourceCreateWithURL(source as CFURL, nil), CGImageSourceGetCount(image) > 0,
                  let output = CGImageDestinationCreateWithURL(target as CFURL, UTType.jpeg.identifier as CFString, 1, nil)
            else { throw ConversionError(name: name) }
            CGImageDestinationAddImageFromSource(output, image, CGImageSourceGetPrimaryImageIndex(image), options as CFDictionary)
            guard CGImageDestinationFinalize(output) else { throw ConversionError(name: name) }
        }
    }
}
