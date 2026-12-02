import Foundation

/// Client for the gateway contract v0 (docs/contract.md): POST /v1/dictate.
struct DictateResult: Decodable {
    let request_id: String
    let text: String
    let raw: String
    let warnings: [String]
}

struct GatewayError: Error, CustomStringConvertible {
    let code: String
    let message: String
    let retryable: Bool
    var description: String { "\(code): \(message)" }
}

struct Gateway {
    var baseURL: URL
    var token: String?

    func dictate(wav: Data, options: [String: Any]) async throws -> DictateResult {
        let boundary = "openvoice-\(UUID().uuidString)"
        var request = URLRequest(url: baseURL.appendingPathComponent("v1/dictate"), timeoutInterval: 60)
        request.httpMethod = "POST"
        request.setValue("multipart/form-data; boundary=\(boundary)", forHTTPHeaderField: "Content-Type")
        if let token { request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
        request.httpBody = Gateway.multipart(boundary: boundary, wav: wav, options: try JSONSerialization.data(withJSONObject: options))
        let (data, response) = try await URLSession.shared.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard status == 200 else {
            struct Body: Decodable { struct E: Decodable { let code: String; let message: String; let retryable: Bool }; let error: E }
            if let e = try? JSONDecoder().decode(Body.self, from: data).error { throw GatewayError(code: e.code, message: e.message, retryable: e.retryable) }
            throw GatewayError(code: "http_\(status)", message: String(decoding: data.prefix(200), as: UTF8.self), retryable: status >= 500)
        }
        return try JSONDecoder().decode(DictateResult.self, from: data)
    }

    static func multipart(boundary: String, wav: Data, options: Data) -> Data {
        var body = Data()
        body += Data("--\(boundary)\r\nContent-Disposition: form-data; name=\"options\"\r\nContent-Type: application/json\r\n\r\n".utf8) + options
        body += Data("\r\n--\(boundary)\r\nContent-Disposition: form-data; name=\"audio\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n".utf8) + wav
        body += Data("\r\n--\(boundary)--\r\n".utf8)
        return body
    }
}
