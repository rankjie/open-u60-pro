import Foundation

@main
struct SMSParserTests {
    static func main() throws {
        let plain = [
            "Welkom! cadeau: 1000 MB voor je prepaid simkaart.",
            "Je simkaart is geactiveerd. Veel plezier!",
            "Café, €5 tegoed en een cadeau 🐼",
            "004100",
            "0041ZZZZ0042",
            ""
        ]
        for body in plain {
            precondition(message(body).content == body, "Plain or incomplete text must remain complete")
        }
        for text in ["Welcome", "中文", "Café €5 🐼", "Line one\nLine two\tend"] {
            let encoded = SMSParser.encodeUCS2Hex(text)
            precondition(message(encoded).content == text, "Complete UTF-16BE text must decode")
            precondition(message(encoded.lowercased()).content == text, "Lowercase hex is accepted")
        }
        precondition(message("D800").content == "D800", "Broken UTF-16 must not produce replacement text")
        let parsed = try CellularLine.decode(["iccid": "890000000000000001", "number": "+12025550101", "source": "manual"])
        precondition(parsed?.number == "+12025550101" && parsed?.simLabel == "SIM ····0001")
        let unknown = try CellularLine.decode(nil)
        precondition(unknown == nil)
        let missingNumber = try CellularLine.decode(["iccid": "890000000000000002", "number": NSNull(), "source": "unavailable"])
        precondition(missingNumber?.label == "SIM ····0002 · Number not set")
        do { _ = try CellularLine.decode(["iccid": "wrong", "number": "+123", "source": "manual"]); preconditionFailure("Bad line accepted") }
        catch LineError.invalid {}
        let noSIM = try CellularLine.current(["sim_states": "sim undetected"])
        precondition(noSIM == nil)
        print("SMSParserTests: whole-message decoding, Unicode, line identity, unknown numbers and malformed input passed")
        let codes: [(String, String?)] = [
            ("【招商银行】您的验证码为 482913，5分钟内有效。", "482913"),
            ("Your Apple ID code is: 739104. Don't share it.", "739104"),
            ("G-583920 is your Google verification code.", "583920"),
            ("动态密码 123456，请勿泄露", "123456"),
            ("您的校验码是0412", "0412"),
            ("验证码 771203，如非本人操作请致电 95555", "771203"),
            ("Your login code is 5521. Ref 99887766", "5521"),
            ("您本月已使用流量 1024MB，余额 35.20元", nil),
            ("Your order 123456789 has shipped", nil),
            ("Meeting moved to 1530 tomorrow", nil),
            ("OTP 12.5034 is not a code", nil),
            ("您尾号8888的验证码为123456", "123456"),
            ("您尾号 6411 的卡验证码 302118，客服 95555", "302118"),
            ("验证码 482913，有效期至 2026年11月6日", "482913"),
            ("Your Microsoft security code is 123 456", "123456"),
            ("验证码：A7K9Q2，请勿泄露", "A7K9Q2"),
            ("Use code SAVE20 for 20% off", nil),
            ("验证码已发送至 138-0013-8000", nil),
            ("您于 2026-11-06 申请的验证码已失效", nil),
            ("取件验证码 1000 元以下免检", nil),
            ("【小红书】您的验证码是: 408988，1分钟内有效。请勿向他人泄漏。如非本人操作，可忽略本消息。", "408988"),
            ("【广发银行】您尾号6892的信用卡本次业务办理的验证码为531247，请确保是您本人办理，慎防诈骗，切勿转发或告知他人，防止资金受损。", "531247"),
            ("【广发银行】您尾号6892信用卡已被暂停使用。为保障您的用卡安全，请确认11月06日20时00分的848.00欧元境外无卡消费成功交易是否为本人操作，如属您本人交易，请点击 https://n.95508.com/PpQoHIxcF 恢复卡片使用。如非本人交易，请致电95508。近期电诈频繁，切勿点击陌生网站链接及泄露卡片信息/短信验证码，勿轻信非我行官方号码95508外的陌生电话、短信，以免资金损失。", nil),
            ("验证码 482913，详见 www.example.com/2026 或 help@1234.cn", "482913"),
            ("验证码请勿告诉他人，客服热线 4008", nil),
            ("", nil),
        ]
        let brands: [(String, String?)] = [
            ("【京东】验证码：482913，您正在登录京东账号", "京东"),
            ("您的验证码为 1234，请勿泄露。【招商银行】", "招商银行"),
            ("[Alipay] Your code is 1234", "Alipay"),
            ("No brackets here", nil),
            ("【】空的", nil),
            ("【这是一个非常非常非常长的不是品牌的括号内容】", nil),
            ("Reply 【1】 to confirm", nil),
        ]
        for (text, expected) in brands {
            let found = SMSParser.senderBrand(in: text)
            precondition(found == expected, "brand for \(text): \(found ?? "nil")")
        }
        for (text, expected) in codes {
            let found = SMSParser.verificationCode(in: text)?.code
            precondition(found == expected, "verification code for \(text): \(found ?? "nil")")
        }
        precondition(SMSParser.verificationCode(in: "您的验证码是 95508，如有疑问请回复", sender: "95508") == nil,
                     "The sender's own number is not a code")
        precondition(SMSParser.verificationCode(in: "您的验证码是 482913", sender: "95508")?.code == "482913")
        let validities: [(String, TimeInterval?)] = [
            ("【小红书】您的验证码是: 408988，1分钟内有效。请勿向他人泄漏。", 60),
            ("【招商银行】您的验证码为 482913，5分钟内有效。", 300),
            ("验证码 771203，有效期为10分钟", 600),
            ("您的验证码：1234，请在 30 分钟内完成验证", 1_800),
            ("验证码 5521，2小时内使用有效", 7_200),
            ("Your code is 739104. It expires in 15 minutes.", 900),
            ("Your verification code is 1234, valid for 10 mins", 600),
            ("Enter 482913 within 90 seconds", 90),
            ("验证码 482913，请勿泄露", nil),
        ]
        for (text, expected) in validities {
            let found = SMSParser.validity(in: text)
            precondition(found == expected, "validity for \(text): \(found.map { "\($0)" } ?? "nil")")
        }
        let received = Date(timeIntervalSince1970: 1_000_000)
        let timed = SMSMessage(id: 1, number: "106", content: "验证码 408988，1分钟内有效", date: received, tag: .unread,
                               groupId: "", memStore: "nv")
        precondition(timed.activeCode(at: received.addingTimeInterval(59))?.code == "408988", "A stated lifetime keeps the code")
        precondition(timed.activeCode(at: received.addingTimeInterval(60)) == nil, "A stated lifetime retires the code")
        let untimed = SMSMessage(id: 2, number: "106", content: "验证码 408988", date: received, tag: .read,
                                 groupId: "", memStore: "nv")
        precondition(untimed.activeCode(at: received.addingTimeInterval(86_399)) != nil, "Unstated lifetimes last a day")
        precondition(untimed.activeCode(at: received.addingTimeInterval(86_400)) == nil, "Unstated lifetimes end after a day")
        let sent = SMSMessage(id: 3, number: "106", content: "验证码 408988", date: received, tag: .sent,
                              groupId: "", memStore: "nv")
        precondition(sent.verificationCode == nil, "Outgoing messages carry no code to offer")
        print("SMSParserTests: verification codes, stated lifetimes and expiry passed")
        let sameContact: [(String, String)] = [
            ("+86 138 0013 8000", "13800138000"),
            ("008613800138000", "138-0013-8000"),
            ("010-12345678", "+86 10 1234 5678"),
            ("+1 (202) 555-0101", "202-555-0101"),
            ("95508", "95508"),
        ]
        for (a, b) in sameContact {
            precondition(ContactDirectory.key(a) != nil && ContactDirectory.key(a) == ContactDirectory.key(b), "\(a) should match \(b)")
        }
        let differentContact: [(String, String)] = [
            ("95508", "106980095508"),
            ("13800138000", "13800138001"),
            ("10086", "10010"),
        ]
        for (a, b) in differentContact {
            precondition(ContactDirectory.key(a) != ContactDirectory.key(b), "\(a) should not match \(b)")
        }
        precondition(ContactDirectory.key("12") == nil, "Too short to identify anyone")
        print("SMSParserTests: contact number matching passed")
        // Real U60 Pro firmware reports sms_nvused_total=0 even when sms_nv_rev_total=100 (full).
        let u60Full = SMSParser.parseCapacity([
            "sms_nv_total": 100, "sms_nvused_total": 0,
            "sms_nv_rev_total": 100, "sms_nv_send_total": 0, "sms_nv_draftbox_total": 0
        ])
        precondition(u60Full.nvUsed == 100 && u60Full.nvTotal == 100 && u60Full.isNVFull && u60Full.isNVNearlyFull)
        let u60Near = SMSParser.parseCapacity([
            "sms_nv_total": 100, "sms_nvused_total": 0,
            "sms_nv_rev_total": 85, "sms_nv_send_total": 5, "sms_nv_draftbox_total": 0
        ])
        precondition(u60Near.nvUsed == 90 && !u60Near.isNVFull && u60Near.isNVNearlyFull)
        let u60Ok = SMSParser.parseCapacity(["sms_nv_total": 100, "sms_nvused_total": 50])
        precondition(u60Ok.nvUsed == 50 && !u60Ok.isNVFull && !u60Ok.isNVNearlyFull)
        print("SMSParserTests: U60 SMS capacity & full/near-full detection passed")
    }

    private static func message(_ body: String) -> SMSMessage {
        let rows: [[String: Any]] = [[
            "id": 1, "number": "PROVIDER", "content": body,
            "date": "26,10,22,12,00,00,+8", "tag": "0", "mem_store": "nv"
        ]]
        let messages = try! SMSParser.parseMessages(["messages": rows])
        precondition(messages.count == 1)
        return messages[0]
    }
}
