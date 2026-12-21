import AVFoundation
import SwiftUI

struct ScannerScreen: View {
    @Environment(\.dismiss) private var dismiss
    @State private var error: String?
    @State private var allowed = false
    var scan: (String) -> Void

    var body: some View {
        NavigationStack {
            Group {
                if let error {
                    ContentUnavailableView(error, systemImage: "camera")
                } else if allowed {
                    ScannerView(scan: scan) { error = $0 }
                        .ignoresSafeArea(edges: .bottom)
                } else {
                    ProgressView()
                }
            }
            .navigationTitle("Scan Computer Code")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } } }
            .task {
                let granted = await AVCaptureDevice.requestAccess(for: .video)
                if granted { allowed = true }
                else { error = "Camera access is required to scan the code." }
            }
        }
    }
}

private struct ScannerView: UIViewControllerRepresentable {
    var scan: (String) -> Void
    var failure: (String) -> Void

    func makeUIViewController(context: Context) -> CameraController { CameraController(scan: scan, failure: failure) }
    func updateUIViewController(_ controller: CameraController, context: Context) {}
}

private final class CameraController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    private let capture = AVCaptureSession()
    private let queue = DispatchQueue(label: "app.slipstream.ios.camera")
    private var preview: AVCaptureVideoPreviewLayer?
    private var finished = false
    private let scan: (String) -> Void
    private let failure: (String) -> Void

    init(scan: @escaping (String) -> Void, failure: @escaping (String) -> Void) {
        self.scan = scan
        self.failure = failure
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { return nil }

    override func viewDidLoad() {
        super.viewDidLoad()
        guard let camera = AVCaptureDevice.default(for: .video),
              let input = try? AVCaptureDeviceInput(device: camera),
              capture.canAddInput(input) else { failure("Camera unavailable."); return }
        capture.addInput(input)
        let output = AVCaptureMetadataOutput()
        guard capture.canAddOutput(output) else { failure("QR scanning unavailable."); return }
        capture.addOutput(output)
        output.setMetadataObjectsDelegate(self, queue: .main)
        output.metadataObjectTypes = [.qr]
        let layer = AVCaptureVideoPreviewLayer(session: capture)
        layer.videoGravity = .resizeAspectFill
        view.layer.addSublayer(layer)
        preview = layer
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        preview?.frame = view.bounds
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        if preview != nil { queue.async { [capture] in capture.startRunning() } }
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        queue.async { [capture] in capture.stopRunning() }
    }

    func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput objects: [AVMetadataObject],
                        from connection: AVCaptureConnection) {
        guard !finished, let code = (objects.first as? AVMetadataMachineReadableCodeObject)?.stringValue,
              code.hasPrefix(Pairing.qrPrefix) else { return }
        finished = true
        scan(code)
    }
}
