import Foundation
import PinnaceProtocol

extension UsageMeter {
  public var title: LocalizedStringResource {
    switch kind {
    case .d1Reads: .Cloudflare.usageD1Reads
    case .d1Writes: .Cloudflare.usageD1Writes
    case .turnTraffic: .Cloudflare.usageTurnTraffic
    }
  }

  public var fraction: Double { min(Double(used) / Double(limit), 1) }

  /// How much is used and when it starts over: "12% used · resets Dec 6", or the time when that is within a day.
  public var summaryText: LocalizedStringResource {
    let percentStyle: FloatingPointFormatStyle<Double>.Percent = .percent.precision(.fractionLength(0))
    let percent = used > 0 && fraction < 0.01 ? "<\(0.01.formatted(percentStyle))" : fraction.formatted(percentStyle)
    let resets = Date(timeIntervalSince1970: Double(resets))
    let reset = resets.timeIntervalSinceNow < 86_400
      ? resets.formatted(date: .omitted, time: .shortened)
      : resets.formatted(.dateTime.month().day())
    return .Cloudflare.usageSummary(percent: percent, reset: reset)
  }

  public var detailTooltip: String {
    let format = { (value: UInt64) in
      kind == .turnTraffic ? Int64(value).formatted(.byteCount(style: .decimal)) : value.formatted(.number.notation(.compactName))
    }
    return "\(format(used)) / \(format(limit))"
  }
}
