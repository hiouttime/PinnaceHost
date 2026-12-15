import CoreMediaIO
import Foundation

// The camera extension: registerassistantservice starts it as its own role user, sandboxed, and keeps it running while
// it is activated.
let provider = CameraProvider(queue: DispatchQueue(label: "camera", qos: .userInteractive))
CMIOExtensionProvider.startService(provider: provider.provider)
CFRunLoopRun()
