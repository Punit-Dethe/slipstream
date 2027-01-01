import SwiftUI

/// How this iPhone reaches the other devices, in the words of the round button at the top of the home page.
struct ConnectionStatus: Equatable {
    enum Tone { case connected, connecting, away }

    var title: String
    var detail: String
    var tone: Tone
    /// There is no computer to reach, only Google Drive.
    var cloudOnly = false
    /// Google Drive next to the devices.
    var cloud: String?

    /// `others` are the devices besides this one, with whether each can be reached. Without a group it is one computer.
    init?(paired: Bool, state: ConnectionState, others: [(name: String, online: Bool)], drive: String?, queued: Int) {
        guard paired, !others.isEmpty else {
            guard let drive else {
                guard paired else { return nil }
                title = "No other device yet"
                detail = "Add one in Settings"
                tone = .away
                return
            }
            title = "Google Drive"
            detail = drive.isEmpty ? "Signed in" : drive
            tone = drive == "Up to date" ? .connected : drive == "Syncing…" ? .connecting : .away
            cloudOnly = true
            return
        }
        let online = others.filter { $0.online }.count
        title = others.count == 1 ? others[0].name : "Your devices"
        if online > 0 {
            tone = .connected
            detail = others.count == 1 ? "Online" : "\(online) of \(others.count) online"
        } else if state == .connecting {
            tone = .connecting
            detail = state.label
        } else {
            tone = .away
            detail = "Offline"
        }
        if queued > 0 { detail += " · Waiting to send" }
        cloud = drive.map { $0.isEmpty ? "Signed in" : $0 }
    }

    var spoken: String {
        if cloudOnly { return "Google Drive, \(detail)" }
        return "\(title), \(detail)"
    }
}

extension ShelfModel {
    var connectionStatus: ConnectionStatus? {
        var others: [(name: String, online: Bool)] = []
        if let pairing {
            if usesGroup, let own = pairing.deviceID {
                others = devices.wire
                    .filter { $0.live && $0.id != own && !devices.setAside($0.id, own: own) }
                    .map { ($0.name.v, deviceOnline($0.id)) }
            } else {
                others = [(pairing.pcName ?? "Your computer", connected)]
            }
        }
        return ConnectionStatus(paired: pairing != nil, state: connectionState, others: others,
                                drive: cloudState.email == nil ? nil : cloudState.status, queued: queued)
    }
}

/// A round button of the home page.
struct RoundToolbarIcon: View {
    var symbol: String
    var faded = false

    var body: some View {
        Image(systemName: symbol)
            .symbolRenderingMode(.monochrome)
            .font(.system(size: 15, weight: .medium))
            .foregroundStyle(faded ? Theme.ink3 : Theme.ink)
            .frame(width: 34, height: 34)
            .background(Theme.card, in: Circle())
            .frame(minHeight: 44)
            .contentShape(.rect)
    }
}

/// The connection to the other devices, left of Settings. It opens the details and Sync Now.
struct ConnectionButton: View {
    @ObservedObject var model: ShelfModel
    @State private var isOpen = false

    var body: some View {
        if let status = model.connectionStatus {
            Button { isOpen = true } label: {
                RoundToolbarIcon(symbol: status.cloudOnly ? "icloud" : "display", faded: status.tone == .away)
                    .overlay(alignment: .center) {
                        if status.tone != .away {
                            Circle()
                                .fill(status.tone == .connected ? Theme.online : Theme.connecting)
                                .frame(width: 7, height: 7)
                                .padding(1.5)
                                .background(Theme.page, in: Circle())
                                .offset(x: 13, y: 13)
                        }
                    }
            }
            .buttonStyle(.plain)
            .accessibilityElement(children: .ignore)
            .accessibilityAddTraits(.isButton)
            .accessibilityLabel(status.spoken)
            .accessibilityHint("Shows the connection")
            .popover(isPresented: $isOpen, arrowEdge: .top) {
                ConnectionDetails(status: status, lastSync: model.lastSync) {
                    isOpen = false
                    model.syncNow()
                }
                .presentationCompactAdaptation(.popover)
            }
            .task {
                guard model.demo == "--screenshot-home-status" else { return }
                try? await Task.sleep(for: .milliseconds(700))
                isOpen = true
            }
        }
    }
}

private struct ConnectionDetails: View {
    var status: ConnectionStatus
    var lastSync: Date?
    var sync: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 11) {
                Circle()
                    .fill(status.tone == .connected ? Theme.online : status.tone == .connecting ? Theme.connecting : Theme.ink3)
                    .frame(width: 8, height: 8)
                VStack(alignment: .leading, spacing: 2) {
                    Text(status.title).font(.subheadline.weight(.semibold)).foregroundStyle(Theme.ink).lineLimit(2)
                    Text(status.detail)
                        .font(.footnote)
                        .foregroundStyle(status.tone == .connected ? Theme.online : Theme.ink2)
                }
            }
            .accessibilityElement(children: .combine)
            Divider()
            if let cloud = status.cloud { row("Google Drive", cloud) }
            if let lastSync { row("Last sync", relativeSyncTime(lastSync, now: Date())) }
            Button(action: sync) { Text("Sync Now").frame(maxWidth: .infinity) }
                .buttonStyle(QuietButtonStyle())
        }
        .padding(18)
        .frame(width: 270)
        .dynamicTypeSize(...DynamicTypeSize.accessibility1)
    }

    private func row(_ name: String, _ value: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Text(name).foregroundStyle(Theme.ink2)
            Spacer(minLength: 0)
            Text(value).foregroundStyle(Theme.ink).multilineTextAlignment(.trailing)
        }
        .font(.footnote)
        .accessibilityElement(children: .combine)
    }
}
