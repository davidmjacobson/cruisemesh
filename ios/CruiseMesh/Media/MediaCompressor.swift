import ImageIO
import UIKit

enum MediaCompressor {
    private static let maxEdge: CGFloat = 1280
    private static let startQuality: CGFloat = 0.82
    private static let minQuality: CGFloat = 0.40
    private static let maxCompressedImageBytes = 120 * 1024

    static func compressImage(data: Data) -> Data? {
        // ImageIO decodes straight to the size needed. Decoding a 48 MP photo
        // in full first costs close to 200 MB, which older phones do not have.
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceThumbnailMaxPixelSize: maxEdge,
        ]
        if let source = CGImageSourceCreateWithData(data as CFData, nil),
           let scaled = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) {
            return compress(image: UIImage(cgImage: scaled))
        }
        guard let image = UIImage(data: data) else { return nil }
        return compress(image: image)
    }

    static func compressImage(url: URL) -> Data? {
        guard let data = try? Data(contentsOf: url) else { return nil }
        return compressImage(data: data)
    }

    static func compress(image: UIImage) -> Data? {
        var targetEdge = maxEdge
        while targetEdge >= 480 {
            let scaled = scaleToMaxEdge(image, maxEdge: targetEdge)
            var quality = startQuality
            repeat {
                if let bytes = scaled.jpegData(compressionQuality: quality),
                   bytes.count <= maxCompressedImageBytes {
                    return bytes
                }
                quality -= 0.08
            } while quality >= minQuality
            targetEdge *= 0.8
        }
        return nil
    }

    private static func scaleToMaxEdge(_ image: UIImage, maxEdge: CGFloat) -> UIImage {
        // Pixels, not points: a renderer left at its default scale draws three
        // pixels per point on most phones, so a 1280 limit produced 3840 and
        // the quality had to be cut to the floor to fit the size budget.
        let size = CGSize(width: image.size.width * image.scale, height: image.size.height * image.scale)
        let longest = max(size.width, size.height)
        guard longest > maxEdge else { return image }
        let scale = maxEdge / longest
        let newSize = CGSize(
            width: (size.width * scale).rounded(),
            height: (size.height * scale).rounded()
        )
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        return UIGraphicsImageRenderer(size: newSize, format: format).image { context in
            // JPEG has no transparency; without this a see-through PNG would
            // come out on black.
            UIColor.white.setFill()
            context.fill(CGRect(origin: .zero, size: newSize))
            image.draw(in: CGRect(origin: .zero, size: newSize))
        }
    }
}
