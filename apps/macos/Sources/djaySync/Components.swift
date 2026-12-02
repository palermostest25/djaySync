import SwiftUI

// Small, native building blocks for the menu bar panel: grouped cards,
// small-caps section headers and status pills. Semantic colours only, so
// light/dark mode and increased contrast work automatically.

struct Card<Content: View>: View {
    @ViewBuilder var content: Content
    var body: some View {
        VStack(alignment: .leading, spacing: 0) { content }
            .padding(.vertical, 6)
            .background(.quaternary.opacity(0.35), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(.quaternary, lineWidth: 0.5))
    }
}

struct SectionHeader<Trailing: View>: View {
    let title: String
    @ViewBuilder var trailing: Trailing
    var body: some View {
        HStack {
            Text(title.uppercased())
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
                .tracking(0.6)
            Spacer()
            trailing
        }
        .padding(.horizontal, 4)
        .accessibilityAddTraits(.isHeader)
    }
}

extension SectionHeader where Trailing == EmptyView {
    init(_ title: String) {
        self.title = title
        self.trailing = EmptyView()
    }
}

struct StatusDot: View {
    let kind: StatusKind
    var body: some View {
        Circle()
            .fill(color)
            .frame(width: 7, height: 7)
            .accessibilityHidden(true)
    }
    var color: Color {
        switch kind {
        case .good: return .green
        case .pending: return .orange
        case .attention: return .red
        }
    }
}

struct Pill: View {
    let text: String
    let kind: StatusKind
    var body: some View {
        HStack(spacing: 5) {
            StatusDot(kind: kind)
            Text(text).font(.caption.weight(.medium))
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .background(.quaternary.opacity(0.5), in: Capsule())
        .accessibilityElement(children: .combine)
    }
}

struct Row<Leading: View, Trailing: View>: View {
    @ViewBuilder var leading: Leading
    @ViewBuilder var trailing: Trailing
    var body: some View {
        HStack(alignment: .center, spacing: 10) {
            leading
            Spacer(minLength: 8)
            trailing
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .contentShape(Rectangle())
    }
}

struct CardDivider: View {
    var body: some View { Divider().padding(.leading, 12) }
}

/// Non-blocking, actionable notice.
struct Banner: View {
    let text: String
    var action: (title: String, run: () -> Void)?
    var dismiss: (() -> Void)?
    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: "exclamationmark.circle.fill").foregroundStyle(.orange)
            Text(text).font(.callout).fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 4)
            if let action { Button(action.title, action: action.run).controlSize(.small) }
            if let dismiss {
                Button(action: dismiss) { Image(systemName: "xmark") }
                    .buttonStyle(.borderless)
                    .accessibilityLabel("Dismiss")
            }
        }
        .padding(10)
        .background(Color.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }
}

struct UsageBar: View {
    let label: String
    let used: UInt64
    let limit: UInt64?
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(label)
                Spacer()
                Text(limit.map { "\(Format.size(used)) of \(Format.size($0))" } ?? Format.size(used))
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            }
            if let limit, limit > 0, limit != UInt64.max {
                ProgressView(value: min(1, Double(used) / Double(limit)))
                    .tint(Double(used) / Double(limit) > 0.85 ? .orange : .accentColor)
            }
        }
        .accessibilityElement(children: .combine)
    }
}
