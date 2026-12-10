// Uso: html2pdf <entrada.html> <salida.pdf>   (WebKit, A4 paginado)
import Cocoa
import WebKit

final class R: NSObject, WKNavigationDelegate {
    let out: URL
    let web: WKWebView
    let win: NSWindow
    init(out: URL) {
        self.out = out
        web = WKWebView(frame: NSRect(x: 0, y: 0, width: 595, height: 842))
        win = NSWindow(contentRect: web.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        super.init()
        win.contentView = web
        web.navigationDelegate = self
    }
    func webView(_ w: WKWebView, didFinish n: WKNavigation!) {
        let pi = NSPrintInfo()
        pi.paperSize = NSSize(width: 595.28, height: 841.89)
        pi.topMargin = 62; pi.bottomMargin = 62; pi.leftMargin = 57; pi.rightMargin = 57
        pi.isHorizontallyCentered = false
        pi.jobDisposition = .save
        pi.dictionary()[NSPrintInfo.AttributeKey.jobSavingURL] = out
        let op = w.printOperation(with: pi)
        op.showsPrintPanel = false; op.showsProgressPanel = false
        op.view?.frame = NSRect(x: 0, y: 0, width: 595.28 - 114, height: 841.89 - 124)
        op.runModal(for: win, delegate: self, didRun: #selector(done), contextInfo: nil)
    }
    @objc func done() { exit(0) }
}
let a = CommandLine.arguments
guard a.count == 3 else { print("uso: html2pdf in.html out.pdf"); exit(2) }
let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
let r = R(out: URL(fileURLWithPath: a[2]))
r.web.loadFileURL(URL(fileURLWithPath: a[1]), allowingReadAccessTo: URL(fileURLWithPath: a[1]).deletingLastPathComponent())
DispatchQueue.main.asyncAfter(deadline: .now() + 60) { print("timeout"); exit(1) }
app.run()
