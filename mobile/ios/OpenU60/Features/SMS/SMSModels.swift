import Foundation

// MARK: - Tag Enum

enum SMSTag: Int, Codable, Sendable {
    case read = 0
    case unread = 1
    case sent = 2
    case failed = 3
    case draft = 4

    var isIncoming: Bool { self == .read || self == .unread }
}

// MARK: - SMS Message

struct SMSMessage: Identifiable, Codable, Equatable, Sendable {
    let id: Int
    let number: String
    let content: String
    let date: Date
    let tag: SMSTag
    let groupId: String
    let memStore: String
    var line: CellularLine? = nil
    var mms: MMSInfo? = nil
    /// Precomputed once at creation/decode time so rendering never re-runs the verification-code parser.
    let cachedVerificationCode: VerificationCode?
    let cachedSenderBrand: String?
    var lineLabel: String { line?.label ?? "Line unknown" }

    private enum CodingKeys: String, CodingKey {
        case id, number, content, date, tag, groupId, memStore, line, mms
    }

    init(
        id: Int,
        number: String,
        content: String,
        date: Date,
        tag: SMSTag,
        groupId: String,
        memStore: String,
        line: CellularLine? = nil,
        mms: MMSInfo? = nil
    ) {
        self.id = id
        self.number = number
        self.content = content
        self.date = date
        self.tag = tag
        self.groupId = groupId
        self.memStore = memStore
        self.line = line
        self.mms = mms
        self.cachedVerificationCode = tag.isIncoming ? SMSParser.verificationCode(in: content, sender: number) : nil
        self.cachedSenderBrand = SMSParser.senderBrand(in: content)
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.init(
            id: try c.decode(Int.self, forKey: .id),
            number: try c.decode(String.self, forKey: .number),
            content: try c.decode(String.self, forKey: .content),
            date: try c.decode(Date.self, forKey: .date),
            tag: try c.decode(SMSTag.self, forKey: .tag),
            groupId: try c.decode(String.self, forKey: .groupId),
            memStore: try c.decode(String.self, forKey: .memStore),
            line: try c.decodeIfPresent(CellularLine.self, forKey: .line),
            mms: try c.decodeIfPresent(MMSInfo.self, forKey: .mms)
        )
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(id, forKey: .id)
        try c.encode(number, forKey: .number)
        try c.encode(content, forKey: .content)
        try c.encode(date, forKey: .date)
        try c.encode(tag, forKey: .tag)
        try c.encode(groupId, forKey: .groupId)
        try c.encode(memStore, forKey: .memStore)
        try c.encodeIfPresent(line, forKey: .line)
        try c.encodeIfPresent(mms, forKey: .mms)
    }
}

// MARK: - MMS

/// An MMS the router was notified of. The firmware keeps only a placeholder SMS; the agent
/// captures the notification and downloads the message when asked.
struct MMSInfo: Codable, Equatable, Sendable {
    enum Status: String, Codable, Sendable {
        case notified, downloading, downloaded, failed
        /// Arrived before the agent captured notifications; there is nothing to download.
        case unavailable
    }
    var id: UUID?
    var from: String?
    var subject: String?
    var size: Int?
    var expiresAt: Int?
    var status: Status
    var error: String?
    var parts: [MMSPart]?

    var isExpired: Bool { expiresAt.map { Date(timeIntervalSince1970: TimeInterval($0)) <= Date() } ?? false }

    static func decode(_ value: Any?) throws -> MMSInfo? {
        guard let value, !(value is NSNull) else { return nil }
        return try JSONDecoder().decode(MMSInfo.self, from: JSONSerialization.data(withJSONObject: value))
    }
}

struct MMSPart: Codable, Equatable, Sendable, Identifiable {
    let index: Int
    let contentType: String
    let name: String?
    let size: Int
    let text: String?
    var id: Int { index }
}

// MARK: - SMS Conversation

struct SMSConversation: Identifiable, Equatable, Sendable {
    var id: String { normalizedNumber }
    let normalizedNumber: String
    let number: String
    var messages: [SMSMessage]
    var unreadCount: Int
    var latestMessage: String
    var latestTime: Date
}

// MARK: - SMS Capacity

struct SMSCapacity: Codable, Equatable, Sendable {
    let nvTotal: Int
    let nvUsed: Int
    let simTotal: Int
    let simUsed: Int
    let unreadCount: Int

    static let empty = SMSCapacity(nvTotal: 0, nvUsed: 0, simTotal: 0, simUsed: 0, unreadCount: 0)

    /// True when the router's NV SMS store is full and rejecting incoming SMS.
    var isNVFull: Bool { nvTotal > 0 && nvUsed >= nvTotal }
    /// True when NV SMS storage is at or above 90% capacity.
    var isNVNearlyFull: Bool { nvTotal > 0 && nvUsed * 10 >= nvTotal * 9 }
}

// MARK: - Parser

enum SMSParser {

    // MARK: Shared immutable helpers

    /// Hoisted out of the per-message path: constructing a `Calendar` costs more than the
    /// date arithmetic it performs, and `parseMessages` runs it up to 500 times per refresh.
    private static let utcCalendar: Calendar = {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "UTC") ?? .gmt
        return calendar
    }()

    private static let gregorianCalendar = Calendar(identifier: .gregorian)

    /// GSM 7-bit default alphabet. Anything outside it forces UCS-2 on send.
    private static let gsm7Alphabet = CharacterSet(charactersIn:
        "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞ ÆæßÉ" +
        " !\"#¤%&'()*+,-./0123456789:;<=>?" +
        "¡ABCDEFGHIJKLMNOPQRSTUVWXYZ" +
        "ÄÖÑÜabcdefghijklmnopqrstuvwxyz" +
        "äöñüà§")

    private static let hexDigits: [Character] = Array("0123456789ABCDEF")

    // MARK: UCS-2

    /// Decode UCS-2 hex string (UTF-16BE, 4 hex chars per code unit) to readable text.
    ///
    /// Accept only a complete, well-formed UTF-16BE value. Firmware variants can
    /// also return plain GSM text; decoding individual valid quads corrupts it.
    static func decodeUCS2Hex(_ hex: String) -> String? {
        guard hex.utf8.count.isMultiple(of: 4) else { return nil }
        var bytes: [UInt8] = []
        bytes.reserveCapacity(hex.utf8.count / 2)

        var unit: UInt16 = 0
        var digitsInQuad = 0
        for byte in hex.utf8 {
            guard let digit = hexDigit(byte) else { return nil }
            unit = (unit << 4) | digit
            digitsInQuad += 1
            if digitsInQuad == 4 {
                bytes.append(UInt8(unit >> 8))
                bytes.append(UInt8(truncatingIfNeeded: unit))
                unit = 0
                digitsInQuad = 0
            }
        }

        return String(bytes: bytes, encoding: .utf16BigEndian)
    }

    private static func hexDigit(_ byte: UInt8) -> UInt16? {
        switch byte {
        case 0x30...0x39: return UInt16(byte - 0x30)        // 0-9
        case 0x41...0x46: return UInt16(byte - 0x41) + 10   // A-F
        case 0x61...0x66: return UInt16(byte - 0x61) + 10   // a-f
        default: return nil
        }
    }

    /// Encode text to UCS-2 hex string (UTF-16BE).
    static func encodeUCS2Hex(_ text: String) -> String {
        var result = ""
        result.reserveCapacity(text.utf16.count * 4)
        for unit in text.utf16 {
            result.append(hexDigits[Int((unit >> 12) & 0xF)])
            result.append(hexDigits[Int((unit >> 8) & 0xF)])
            result.append(hexDigits[Int((unit >> 4) & 0xF)])
            result.append(hexDigits[Int(unit & 0xF)])
        }
        return result
    }

    // MARK: Dates

    /// Parse ZTE date format "YY,MM,DD,HH,MM,SS,TZ" to Date.
    static func parseSMSDate(_ dateStr: String) -> Date {
        let parts = dateStr.split(separator: ",")
        guard parts.count >= 6 else { return Date() }

        var components = DateComponents()
        components.year = (Int(parts[0]) ?? 0) + 2000
        components.month = Int(parts[1]) ?? 1
        components.day = Int(parts[2]) ?? 1
        components.hour = Int(parts[3]) ?? 0
        components.minute = Int(parts[4]) ?? 0
        components.second = Int(parts[5]) ?? 0

        // Parse timezone offset if present (e.g. "+0", "+32" = +8h in quarter-hours)
        if parts.count >= 7,
           let quarters = Int(parts[6].trimmingCharacters(in: .whitespaces)) {
            components.timeZone = TimeZone(secondsFromGMT: quarters * 15 * 60)
        }

        return utcCalendar.date(from: components) ?? Date()
    }

    static func validatedDate(_ text: String) throws -> Date {
        let fields = text.split(separator: ",", omittingEmptySubsequences: false)
        guard fields.count == 7, let year = Int(fields[0]), (0...99).contains(year),
              let month = Int(fields[1]), (1...12).contains(month),
              let day = Int(fields[2]), (1...31).contains(day),
              let hour = Int(fields[3]), (0...23).contains(hour),
              let minute = Int(fields[4]), (0...59).contains(minute),
              let second = Int(fields[5]), (0...59).contains(second),
              let zone = Int(fields[6]), (-48...56).contains(zone) else { throw SMSDeliveryError.invalid }
        let date = parseSMSDate(text)
        var calendar = utcCalendar
        calendar.timeZone = TimeZone(secondsFromGMT: zone * 900)!
        let actual = calendar.dateComponents([.year, .month, .day, .hour, .minute, .second], from: date)
        guard actual.year == year + 2000, actual.month == month, actual.day == day,
              actual.hour == hour, actual.minute == minute, actual.second == second else { throw SMSDeliveryError.invalid }
        return date
    }

    /// Format current time in ZTE SMS send format (semicolons, tz in hours).
    /// JS: "YY;MM;DD;HH;MM;SS;+TZ" where TZ is offset in hours.
    static func formatSMSTime() -> String {
        let now = Date()
        let tz = TimeZone.current
        let comps = gregorianCalendar.dateComponents(in: tz, from: now)

        let year = (comps.year ?? 2026) % 100
        let offsetHours = tz.secondsFromGMT() / 3600
        let tzStr = offsetHours >= 0 ? "+\(offsetHours)" : "\(offsetHours)"

        return String(format: "%02d;%02d;%02d;%02d;%02d;%02d;%@",
                      year, comps.month ?? 1, comps.day ?? 1,
                      comps.hour ?? 0, comps.minute ?? 0, comps.second ?? 0, tzStr)
    }

    // MARK: Senders

    /// Determine encode type for sending.
    static func getEncodeType(_ text: String) -> String {
        if text.unicodeScalars.allSatisfy({ gsm7Alphabet.contains($0) }) {
            return "GSM7_default"
        }
        return "UNICODE"
    }

    /// Normalize a sender into a conversation key.
    ///
    /// Numeric senders collapse to their last 8 digits so that "+1 555 010 1234",
    /// "5550101234" and "005550101234" share one thread. Alphanumeric sender IDs
    /// ("AMAZON", "VM-HDFCBK") contain no meaningful digits, so they keep their own
    /// case-folded identity — stripping to digits would merge every bank, carrier and
    /// marketing sender into a single empty-keyed conversation.
    static func normalizeNumber(_ number: String) -> String {
        let trimmed = number.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.contains(where: \.isLetter) {
            return trimmed.uppercased()
        }

        let digits = trimmed.filter(\.isNumber)
        guard !digits.isEmpty else { return trimmed }
        return digits.count > 8 ? String(digits.suffix(8)) : digits
    }

    /// Group messages into conversations by normalized sender.
    static func groupIntoConversations(_ messages: [SMSMessage]) -> [SMSConversation] {
        var grouped: [String: [SMSMessage]] = [:]
        grouped.reserveCapacity(messages.count)

        for msg in messages {
            let key = normalizeNumber(msg.number)
            grouped[key, default: []].append(msg)
        }

        return grouped.map { key, msgs in
            let sorted = msgs.sorted { $0.date == $1.date ? $0.id < $1.id : $0.date < $1.date }
            let latest = sorted.last!
            let unread = msgs.reduce(into: 0) { count, msg in
                if msg.tag == .unread { count += 1 }
            }
            // Use the longest number variant as display number
            let displayNumber = msgs.max(by: { $0.number.count < $1.number.count })?.number ?? latest.number

            return SMSConversation(
                normalizedNumber: key,
                number: displayNumber,
                messages: sorted,
                unreadCount: unread,
                latestMessage: latest.content,
                latestTime: latest.date
            )
        }.sorted { $0.latestTime > $1.latestTime }
    }

    /// Parse raw SMS data from the agent into SMSMessage array.
    /// Response format: { "messages": [ { "id":Int, "number":String, "content":String(UCS2hex),
    ///   "date":"YY,MM,DD,HH,MM,SS,TZ", "tag":"0".."4", "draft_group_id":String, "mem_store":String } ] }
    static func parseMessages(_ data: [String: Any]) throws -> [SMSMessage] {
        guard let list = data["messages"] as? [[String: Any]] else { throw SMSDeliveryError.invalid }

        return try list.map { item -> SMSMessage in
            guard let id = item["id"] as? Int,
                  let number = item["number"] as? String,
                  let body = item["content"] as? String,
                  let dateStr = item["date"] as? String,
                  let tagStr = item["tag"] as? String,
                  let tagInt = Int(tagStr),
                  let tag = SMSTag(rawValue: tagInt) else { throw SMSDeliveryError.invalid }

            let content = decodeUCS2Hex(body) ?? body

            return SMSMessage(
                id: id,
                number: number,
                content: content,
                date: try validatedDate(dateStr),
                tag: tag,
                groupId: item["draft_group_id"] as? String ?? "",
                memStore: item["mem_store"] as? String ?? "nv",
                line: try CellularLine.decode(item["line"]),
                mms: try MMSInfo.decode(item["mms"])
            )
        }
    }

    /// Parse capacity response.
    /// U60 Pro firmware often reports `sms_nvused_total: 0` even when `sms_nv_rev_total`
    /// is at capacity (e.g. 100/100); fall back to summing inbox + sent + draft counts.
    static func parseCapacity(_ data: [String: Any]) -> SMSCapacity {
        let nvTotal = data["sms_nv_total"] as? Int ?? 0
        let nvUsedReported = data["sms_nvused_total"] as? Int ?? 0
        let nvUsedSum = (data["sms_nv_rev_total"] as? Int ?? 0)
            + (data["sms_nv_send_total"] as? Int ?? 0)
            + (data["sms_nv_draftbox_total"] as? Int ?? 0)
        let simTotal = data["sms_sim_total"] as? Int ?? 0
        let simUsedReported = data["sms_simused_total"] as? Int ?? 0
        let simUsedSum = (data["sms_sim_rev_total"] as? Int ?? 0)
            + (data["sms_sim_send_total"] as? Int ?? 0)
            + (data["sms_sim_draftbox_total"] as? Int ?? 0)
        let unread = (data["sms_dev_unread_num"] as? Int ?? 0)
            + (data["sms_sim_unread_num"] as? Int ?? 0)
        return SMSCapacity(
            nvTotal: nvTotal,
            nvUsed: max(nvUsedReported, nvUsedSum),
            simTotal: simTotal,
            simUsed: max(simUsedReported, simUsedSum),
            unreadCount: unread
        )
    }
}

// MARK: - Verification codes

/// A one-time code and how long the sender says it stays valid.
struct VerificationCode: Equatable, Sendable {
    let code: String
    /// The stated lifetime, as in "5分钟内有效" or "valid for 10 minutes"; nil when the message does not say.
    let validity: TimeInterval?
}

extension SMSParser {
    /// Codes without a stated lifetime are offered for a day.
    static let unstatedCodeLifetime: TimeInterval = 86_400

    private static let codeKeywords = ["验证码", "校验码", "动态码", "动态密码", "确认码", "验证代码", "安全码", "短信码",
                                       "verification code", "verification", "passcode", "security code", "code", "otp"]
    private static let codeKeywordPatterns: [(chars: [Character], specific: Bool)] = codeKeywords.map {
        (Array($0), $0 != "code")
    }
    private static let alphanumericFillers: Set<String> = [" ", ":", "：", "为", "是", "is"]
    /// Text right before a number that makes it part of an account, card or phone reference.
    private static let referencePrefixes = ["尾号", "末四位", "末4位", "后四位", "后4位", "账号", "卡号", "手机号",
                                            "致电", "拨打", "电话", "号码", "热线", "客服",
                                            "ending in", "ending", "ends in", "ends with", "no.", "#", "call", "tel"]
    /// Text right after a number that makes it a quantity, date or amount.
    private static let unitSuffixes = ["年", "月", "日", "号", "元", "块", "分钟", "小时", "秒", "天", "次", "条", "个",
                                       "%", "mb", "gb", "kb"]

    /// The one-time code a message carries: a 4–8 digit run standing on its own (or two groups of
    /// three, as in 123 456), closest to a code keyword and within 40 characters of it; a run after
    /// the keyword wins a tie. Letters-and-digits codes count only right after a specific keyword,
    /// as in 验证码：A7K9Q2. Amounts, dates, card endings, phone numbers (including the sender's
    /// own), web and mail addresses and order numbers are not codes.
    static func verificationCode(in text: String, sender: String? = nil) -> VerificationCode? {
        guard let code = code(in: text, sender: sender) else { return nil }
        return VerificationCode(code: code, validity: validity(in: text))
    }

    private static func code(in text: String, sender: String?) -> String? {
        // Service senders quote their own number ("请致电95508") in warnings about codes.
        let senderDigits = sender.map { String($0.filter { $0.isASCII && $0.isNumber }) } ?? ""
        let characters = Array(text)
        let lower = Array(text.lowercased())
        guard characters.count == lower.count else { return nil }
        var keywords: [(range: Range<Int>, specific: Bool)] = []
        for entry in codeKeywordPatterns {
            let pattern = entry.chars
            guard pattern.count <= lower.count else { continue }
            for start in 0...(lower.count - pattern.count)
                where lower[start..<start + pattern.count].elementsEqual(pattern) {
                let range = start..<start + pattern.count
                // "code" inside "security code" or "verification code" is the same keyword.
                if !keywords.contains(where: { $0.range.overlaps(range) }) {
                    keywords.append((range, entry.specific))
                }
            }
        }
        guard !keywords.isEmpty else { return nil }

        func isDigit(_ position: Int) -> Bool {
            characters.indices.contains(position) && characters[position].isASCII && characters[position].isNumber
        }
        func isLetter(_ position: Int) -> Bool {
            characters.indices.contains(position) && characters[position].isASCII && characters[position].isLetter
        }

        if let code = alphanumericCode(characters, keywords: keywords.filter(\.specific).map(\.range), isDigit: isDigit, isLetter: isLetter) {
            return code
        }

        var best: (code: String, score: Int)?
        var index = 0
        while index < characters.count {
            guard isDigit(index) else { index += 1; continue }
            var end = index
            while isDigit(end) { end += 1 }
            var code = String(characters[index..<end])
            // Two groups of three, as in "123 456" or "123-456".
            if end - index == 3, characters.indices.contains(end), [" ", "-"].contains(characters[end]),
               (end + 1..<end + 4).allSatisfy(isDigit), !isDigit(end + 4) {
                code += String(characters[end + 1..<end + 4])
                end += 4
            }
            // A run glued to letters (an ID such as AB1234) or part of a decimal, date or phone number is not a code.
            func separator(_ position: Int, digitAt neighbour: Int) -> Bool {
                characters.indices.contains(position) && [".", ",", "-", ":", "/"].contains(characters[position])
                    && isDigit(neighbour)
            }
            // Part of a web or mail address, as in n.95508.com or help@1234.cn.
            func address(_ position: Int, neighbour: Int) -> Bool {
                characters.indices.contains(position) && [".", "/", "@"].contains(characters[position])
                    && (isDigit(neighbour) || isLetter(neighbour))
            }
            let embedded = isLetter(index - 1) || isLetter(end)
                || separator(index - 1, digitAt: index - 2) || separator(end, digitAt: end + 1)
                || address(index - 1, neighbour: index - 2) || address(end, neighbour: end + 1)
            let isSender = !senderDigits.isEmpty
                && (code == senderDigits || (code.count >= 5 && senderDigits.hasSuffix(code)))
            if (4...8).contains(code.count), !embedded, !isSender,
               !hasReferencePrefix(lower, before: index), !hasUnitSuffix(lower, after: end) {
                // Distance to the nearest keyword, doubled, plus one when the run comes before it.
                let score = keywords.map { keyword in
                    keyword.range.upperBound <= index
                        ? (index - keyword.range.upperBound) * 2
                        : max(0, keyword.range.lowerBound - end) * 2 + 1
                }.min()!
                if score <= 81, best.map({ score < $0.score }) ?? true {
                    best = (code, score)
                }
            }
            index = end
        }
        return best?.code
    }

    /// 4–8 letters and digits, at least one of each, right after a keyword and an optional
    /// "is", "为", "是" or colon. Letters must be upper case, so ordinary words never qualify.
    private static func alphanumericCode(_ characters: [Character], keywords: [Range<Int>],
                                         isDigit: (Int) -> Bool, isLetter: (Int) -> Bool) -> String? {
        for keyword in keywords {
            var start = keyword.upperBound
            let fillers = alphanumericFillers
            var skipped = 0
            while start < characters.count, skipped < 6 {
                if start + 1 < characters.count, fillers.contains(String(characters[start...start + 1]).lowercased()) {
                    start += 2
                } else if fillers.contains(String(characters[start])) {
                    start += 1
                } else {
                    break
                }
                skipped += 1
            }
            var end = start
            while isDigit(end) || isLetter(end) { end += 1 }
            let run = characters[start..<end]
            if (4...8).contains(run.count),
               run.contains(where: \.isNumber), run.contains(where: \.isLetter),
               run.allSatisfy({ $0.isNumber || $0.isUppercase }) {
                return String(run)
            }
        }
        return nil
    }

    private static func hasReferencePrefix(_ lower: [Character], before index: Int) -> Bool {
        let preceding = String(lower[max(0, index - 10)..<index]).trimmingCharacters(in: .whitespaces)
        return referencePrefixes.contains { preceding.hasSuffix($0) }
    }

    private static func hasUnitSuffix(_ lower: [Character], after end: Int) -> Bool {
        let following = String(lower[end..<min(lower.count, end + 4)]).trimmingCharacters(in: .whitespaces)
        return unitSuffixes.contains { following.hasPrefix($0) }
    }

    private static let validityPatterns: [Regex<AnyRegexOutput>] = [
        #"(\d+)\s*(分钟|分|小时|秒)钟?内(?:有效|输入|使用|完成)"#,
        #"有效(?:期|时间)?(?:为|是|:|：)?\s*(\d+)\s*(分钟|分|小时|秒)"#,
        #"(?:在|于)\s*(\d+)\s*(分钟|小时|秒)内"#,
        #"(?i)(?:valid|expires?|expiring)\s+(?:for|in|within|after)\s+(\d+)\s*(minutes?|mins?|hours?|hrs?|seconds?|secs?)"#,
        #"(?i)within\s+(\d+)\s*(minutes?|mins?|hours?|hrs?|seconds?|secs?)"#,
    ].map { try! Regex($0) }

    /// The lifetime a message states for its code.
    static func validity(in text: String) -> TimeInterval? {
        for pattern in validityPatterns {
            guard let match = text.firstMatch(of: pattern),
                  let amount = match.output[1].substring.flatMap({ Double($0) }), amount > 0,
                  let unit = match.output[2].substring?.lowercased() else { continue }
            let seconds: Double = switch unit.first {
            case "小", "h": 3_600
            case "秒", "s": 1
            default: 60
            }
            return amount * seconds
        }
        return nil
    }
}

extension SMSMessage {
    /// The precomputed code an incoming message carries.
    var verificationCode: VerificationCode? { cachedVerificationCode }

    /// The precomputed service brand signature, e.g. "京东" or "Alipay".
    var senderBrand: String? { cachedSenderBrand }

    /// When the code stops being offered: its stated lifetime, otherwise a day after arrival.
    func codeExpiry(_ code: VerificationCode) -> Date {
        date.addingTimeInterval(code.validity ?? SMSParser.unstatedCodeLifetime)
    }

    /// The code while it can still be used.
    func activeCode(at now: Date) -> VerificationCode? {
        verificationCode.flatMap { now < codeExpiry($0) ? $0 : nil }
    }
}

// MARK: - Sender brand

extension SMSParser {
    /// The signature service senders put at the start or end of a message, as in 【京东】 or [Alipay].
    static func senderBrand(in text: String) -> String? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        for (open, close) in [("【", "】"), ("[", "]")] {
            if trimmed.hasPrefix(open), let end = trimmed.range(of: close) {
                return brand(String(trimmed[trimmed.index(after: trimmed.startIndex)..<end.lowerBound]))
            }
            if trimmed.hasSuffix(close), let start = trimmed.range(of: open, options: .backwards) {
                return brand(String(trimmed[start.upperBound..<trimmed.index(before: trimmed.endIndex)]))
            }
        }
        return nil
    }

    private static func brand(_ value: String) -> String? {
        let name = value.trimmingCharacters(in: .whitespaces)
        return (1...12).contains(name.count) ? name : nil
    }
}
