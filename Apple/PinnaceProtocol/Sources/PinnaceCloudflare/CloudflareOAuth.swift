import Foundation
import PinnaceProtocol

/// What signing in to Cloudflare lets Pinnace do, for the person to read first. The sign-in itself is the core's
/// (`CloudflareRemote` on a host, `CloudflareSignIn` on a phone).
public enum CloudflareOAuth {
  public struct Permission: Sendable {
    public let symbol: String
    public let title: LocalizedStringResource
    public let detail: LocalizedStringResource
  }

  public static let permissions: [Permission] = [
    Permission(
      symbol: "cylinder.split.1x2",
      title: .Cloudflare.permissionD1Title,
      detail: .Cloudflare.permissionD1Detail
    ),
    Permission(
      symbol: "arrow.triangle.branch",
      title: .Cloudflare.permissionRealtimeTitle,
      detail: .Cloudflare.permissionRealtimeDetail
    ),
    Permission(
      symbol: "chart.bar",
      title: .Cloudflare.permissionAccountTitle,
      detail: .Cloudflare.permissionAccountDetail
    ),
    Permission(
      symbol: "arrow.clockwise.circle",
      title: .Cloudflare.permissionOfflineTitle,
      detail: .Cloudflare.permissionOfflineDetail
    ),
  ]

  /// What Cloudflare's free plan includes of what Pinnace uses.
  public static let freeTierSummary: LocalizedStringResource = .Cloudflare.freeTierSummary

  /// The page the browser shows once Cloudflare sends it back to the host, in the language Pinnace speaks to the
  /// person in.
  public static var redirectPage: RedirectPage {
    RedirectPage(
      language: Bundle.module.preferredLocalizations.first ?? "en",
      signedInTitle: String(localized: .Cloudflare.redirectSignedInTitle),
      signedInDetail: String(localized: .Cloudflare.redirectSignedInDetail),
      notSignedInTitle: String(localized: .Cloudflare.redirectNotSignedInTitle),
      notSignedInDetail: String(localized: .Cloudflare.redirectNotSignedInDetail)
    )
  }
}

extension CloudflareError {
  /// What went wrong, for the person; Cloudflare's own words and the details go into it as they are.
  public var message: LocalizedStringResource {
    switch self {
    case .Denied(let reason): .Cloudflare.errorDenied(reason: reason)
    case .Malformed(let detail): .Cloudflare.errorMalformed(detail: detail)
    case .NoRefreshToken: .Cloudflare.errorNoRefreshToken
    case .SignInExpired(let reason): .Cloudflare.errorSignInExpired(reason: reason)
    case .NoAccount: .Cloudflare.errorNoAccount
    case .Network(let detail): .Cloudflare.errorUnreachable(detail: detail)
    }
  }
}
