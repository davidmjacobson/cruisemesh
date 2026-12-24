import SwiftUI
import XCTest
@testable import CruiseMesh

@MainActor
final class ChatBubbleLayoutTests: XCTestCase {
    private let offered = CGSize(width: 340, height: 4_000)

    private func size<V: View>(_ view: V) -> CGSize {
        UIHostingController(rootView: view).sizeThatFits(in: offered)
    }

    private func bubble(_ text: String) -> some View {
        ChatBubbleLayout(spacing: 6) {
            Text(text)
            Text("10:15 PM").font(.caption2).chatBubbleFooter()
        }
    }

    func testAShortMessageWithATimeStaysNarrow() {
        let text = size(Text("History message 102"))
        XCTAssertEqual(size(bubble("History message 102")).width, text.width, accuracy: 1)
    }

    func testAOneLetterMessageIsAsWideAsItsTime() {
        let time = size(Text("10:15 PM").font(.caption2))
        XCTAssertEqual(size(bubble("k")).width, time.width, accuracy: 1)
    }

    func testALongMessageWrapsInsideTheOfferedWidth() {
        let text = String(repeating: "Meet us by the pool. ", count: 20)
        let measured = size(bubble(text))
        XCTAssertLessThanOrEqual(measured.width, offered.width)
        XCTAssertGreaterThan(measured.width, offered.width * 0.8)
        XCTAssertGreaterThan(measured.height, size(Text(text)).height)
    }

    func testAQuoteDoesNotStretchAShortReply() {
        let quote = QuotedMessageBlock(
            preview: QuotedMessagePreview(senderLabel: "Bob", text: "Dinner?", target: nil),
            accentColor: .accentColor,
            contentColor: .primary
        )
        let measured = size(ChatBubbleLayout(spacing: 6) {
            quote
            Text("Yes")
            Text("10:15 PM").font(.caption2).chatBubbleFooter()
        })
        XCTAssertLessThan(measured.width, offered.width * 0.6)
    }

    func testTheShorePassNoticeStopsGrowingAtTheLargestTextSizes() {
        let notice = ComposerReachNotice(reach: .neitherDirectionWorks, contactName: "Bob")
        XCTAssertEqual(
            size(notice.environment(\.dynamicTypeSize, .accessibility5)).height,
            size(notice.environment(\.dynamicTypeSize, .accessibility1)).height,
            accuracy: 1
        )
    }
}
