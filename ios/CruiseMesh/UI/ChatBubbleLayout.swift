import SwiftUI

/// Stacks a bubble's quote, body and time row, and makes the bubble only as
/// wide as the widest of them needs.
///
/// A stack cannot do this: pushing the time to the trailing edge takes a
/// spacer, and a spacer stretches the bubble across the whole screen even for
/// a one-word message.
struct ChatBubbleLayout: Layout {
    var spacing: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = contentWidth(proposal: proposal, subviews: subviews)
        let sizes = subviews.map { $0.sizeThatFits(ProposedViewSize(width: width, height: nil)) }
        return CGSize(
            width: sizes.map(\.width).max() ?? 0,
            height: sizes.map(\.height).reduce(0, +) + spacing * CGFloat(max(sizes.count - 1, 0))
        )
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var y = bounds.minY
        for subview in subviews {
            let offer = ProposedViewSize(width: bounds.width, height: nil)
            let size = subview.sizeThatFits(offer)
            let x = subview[ChatBubbleFooterKey.self] ? bounds.maxX - size.width : bounds.minX
            subview.place(at: CGPoint(x: x, y: y), anchor: .topLeading, proposal: offer)
            y += size.height + spacing
        }
    }

    /// The widest part's natural width, or what the row offers if that is less.
    private func contentWidth(proposal: ProposedViewSize, subviews: Subviews) -> CGFloat {
        let natural = subviews.map { $0.sizeThatFits(.unspecified).width }.max() ?? 0
        return min(natural, proposal.width ?? natural)
    }
}

private struct ChatBubbleFooterKey: LayoutValueKey {
    static let defaultValue = false
}

extension View {
    /// Marks the time row, which sits at the bubble's trailing edge.
    func chatBubbleFooter() -> some View {
        layoutValue(key: ChatBubbleFooterKey.self, value: true)
    }
}
