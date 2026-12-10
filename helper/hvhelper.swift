import Foundation

// hvhelper: status <path>  -> JSON {"uploaded":bool,"downloaded":bool,"uploading":bool}
//           evict <path>   -> evicts local copy
func status(_ url: URL) -> String {
    let keys: Set<URLResourceKey> = [.ubiquitousItemIsUploadedKey, .ubiquitousItemIsUploadingKey, .ubiquitousItemDownloadingStatusKey, .ubiquitousItemUploadingErrorKey]
    guard let v = try? url.resourceValues(forKeys: keys) else { return "{\"error\":\"resourceValues\"}" }
    let up = v.ubiquitousItemIsUploaded ?? false
    let uping = v.ubiquitousItemIsUploading ?? false
    let dl = v.ubiquitousItemDownloadingStatus == .current
    let err = v.ubiquitousItemUploadingError != nil
    return "{\"uploaded\":\(up),\"uploading\":\(uping),\"downloaded\":\(dl),\"error\":\(err)}"
}

let a = CommandLine.arguments
guard a.count >= 3 else { FileHandle.standardError.write(Data("usage: hvhelper status|evict <path>\n".utf8)); exit(2) }
let url = URL(fileURLWithPath: a[2])
switch a[1] {
case "status": print(status(url))
case "evict":
    do { try FileManager.default.evictUbiquitousItem(at: url); print("{\"ok\":true}") }
    catch { print("{\"ok\":false,\"error\":\"\(error.localizedDescription)\"}"); exit(1) }
default: exit(2)
}
