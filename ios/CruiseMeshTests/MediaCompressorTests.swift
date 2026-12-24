import XCTest
@testable import CruiseMesh

final class MediaCompressorTests: XCTestCase {

    private func photo(width: CGFloat, height: CGFloat, scale: CGFloat = 1) -> UIImage {
        let format = UIGraphicsImageRendererFormat()
        format.scale = scale
        return UIGraphicsImageRenderer(size: CGSize(width: width, height: height), format: format).image { context in
            for step in 0..<40 {
                UIColor(hue: CGFloat(step) / 40, saturation: 0.7, brightness: 0.9, alpha: 1).setFill()
                context.fill(CGRect(x: width * CGFloat(step) / 40, y: 0, width: width / 40 + 1, height: height))
            }
        }
    }

    private func pixelSize(_ jpeg: Data) throws -> CGSize {
        let image = try XCTUnwrap(UIImage(data: jpeg)?.cgImage)
        return CGSize(width: image.width, height: image.height)
    }

    func testTheEdgeLimitIsInPixelsOnEveryScreen() throws {
        let jpeg = try XCTUnwrap(MediaCompressor.compress(image: photo(width: 4_000, height: 3_000)))
        XCTAssertEqual(try pixelSize(jpeg), CGSize(width: 1_280, height: 960))
    }

    func testAHighScaleImageIsMeasuredInPixelsToo() throws {
        let jpeg = try XCTUnwrap(MediaCompressor.compress(image: photo(width: 1_000, height: 500, scale: 3)))
        XCTAssertEqual(try pixelSize(jpeg), CGSize(width: 1_280, height: 640))
    }

    func testPickedFileBytesTakeTheSamePath() throws {
        let original = try XCTUnwrap(photo(width: 4_000, height: 3_000).jpegData(compressionQuality: 0.9))
        let jpeg = try XCTUnwrap(MediaCompressor.compressImage(data: original))
        XCTAssertEqual(try pixelSize(jpeg), CGSize(width: 1_280, height: 960))
        XCTAssertLessThanOrEqual(jpeg.count, 120 * 1_024)
    }

    func testBytesThatAreNotAnImageAreRefused() {
        XCTAssertNil(MediaCompressor.compressImage(data: Data("not a photo".utf8)))
    }
}
