//! Decoding of the pieces an MMS arrives in: the GSM SMS-DELIVER carrying a WAP push
//! (3GPP TS 23.040), the WSP push and multipart encodings (WAP-230), and the MMS PDUs
//! themselves (OMA-MMS-ENC 1.2).

/// The WAP push port an MMS notification is addressed to.
const WAP_PUSH_PORT: u16 = 2948;

#[derive(Debug, Clone, PartialEq)]
pub struct Deliver {
    pub sender: String,
    /// Service-centre time stamp fields: year (2 digits), month, day, hour, minute, second,
    /// time zone in quarter hours. The firmware stores the same fields in its SMS database.
    pub timestamp: [i32; 7],
    pub destination_port: Option<u16>,
    /// (reference, total, sequence) of a concatenated message.
    pub concat: Option<(u16, u8, u8)>,
    pub data: Vec<u8>,
}

impl Deliver {
    pub fn is_wap_push(&self) -> bool {
        self.destination_port == Some(WAP_PUSH_PORT)
    }
}

/// Parses a GSM point-to-point SMS-DELIVER as read from the modem: SMSC address, then the TPDU.
pub fn parse_deliver(raw: &[u8]) -> Result<Deliver, &'static str> {
    let mut r = Reader::new(raw);
    let smsc_len = r.u8()? as usize;
    r.take(smsc_len)?;
    let first = r.u8()?;
    if first & 0x03 != 0 {
        return Err("not_sms_deliver");
    }
    let digits = r.u8()? as usize;
    let toa = r.u8()?;
    let address = r.take(digits.div_ceil(2))?;
    let sender = if toa & 0x70 == 0x50 {
        unpack_gsm7(address, digits * 4 / 7)
    } else {
        let mut s = String::new();
        if toa & 0x70 == 0x10 {
            s.push('+');
        }
        for (i, byte) in address.iter().enumerate() {
            for (n, nibble) in [byte & 0x0F, byte >> 4].into_iter().enumerate() {
                if i * 2 + n < digits {
                    s.push(match nibble {
                        0..=9 => char::from(b'0' + nibble),
                        10 => '*',
                        11 => '#',
                        12 => 'a',
                        13 => 'b',
                        14 => 'c',
                        _ => return Err("invalid_sms_address"),
                    });
                }
            }
        }
        s
    };
    let _pid = r.u8()?;
    let dcs = r.u8()?;
    let scts = r.take(7)?;
    let swapped = |b: u8| i32::from(b & 0x0F) * 10 + i32::from(b >> 4);
    let zone = i32::from(scts[6] & 0xF7);
    let zone = (zone & 0x0F) * 10 + (zone >> 4);
    let timestamp = [
        swapped(scts[0]),
        swapped(scts[1]),
        swapped(scts[2]),
        swapped(scts[3]),
        swapped(scts[4]),
        swapped(scts[5]),
        if scts[6] & 0x08 != 0 { -zone } else { zone },
    ];
    let udl = r.u8()? as usize;
    // WAP push travels as 8-bit data; a 7-bit or UCS-2 message is never a push.
    let eight_bit = match dcs >> 4 {
        0x0..=0x3 => (dcs >> 2) & 0x03 == 1,
        0xF => dcs & 0x04 != 0,
        _ => false,
    };
    if !eight_bit {
        return Ok(Deliver { sender, timestamp, destination_port: None, concat: None, data: Vec::new() });
    }
    let mut ud = r.take(udl)?;
    let mut destination_port = None;
    let mut concat = None;
    if first & 0x40 != 0 {
        let udhl = *ud.first().ok_or("truncated_sms")? as usize;
        let mut h = Reader::new(ud.get(1..1 + udhl).ok_or("truncated_sms")?);
        while h.remaining() > 0 {
            let iei = h.u8()?;
            let len = h.u8()? as usize;
            let value = h.take(len)?;
            match (iei, value.len()) {
                (0x00, 3) => concat = Some((u16::from(value[0]), value[1], value[2])),
                (0x08, 4) => concat = Some((u16::from_be_bytes([value[0], value[1]]), value[2], value[3])),
                (0x04, 2) => destination_port = Some(u16::from(value[0])),
                (0x05, 4) => destination_port = Some(u16::from_be_bytes([value[0], value[1]])),
                _ => {}
            }
        }
        ud = &ud[1 + udhl..];
    }
    Ok(Deliver { sender, timestamp, destination_port, concat, data: ud.to_vec() })
}

fn unpack_gsm7(bytes: &[u8], count: usize) -> String {
    const BASIC: &str = "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞ\u{1b}ÆæßÉ !\"#¤%&'()*+,-./0123456789:;<=>?¡ABCDEFGHIJKLMNOPQRSTUVWXYZÄÖÑÜ§¿abcdefghijklmnopqrstuvwxyzäöñüà";
    let table: Vec<char> = BASIC.chars().collect();
    (0..count)
        .filter_map(|i| {
            let bit = i * 7;
            let low = u16::from(*bytes.get(bit / 8)?);
            let high = u16::from(bytes.get(bit / 8 + 1).copied().unwrap_or(0));
            let septet = (((high << 8) | low) >> (bit % 8)) & 0x7F;
            table.get(septet as usize).copied()
        })
        .collect()
}

/// The body of a WSP push carrying an MMS PDU.
pub fn wap_push_mms_body(push: &[u8]) -> Result<&[u8], &'static str> {
    let mut r = Reader::new(push);
    let _tid = r.u8()?;
    if r.u8()? != 0x06 {
        return Err("not_wap_push");
    }
    let headers_len = r.uintvar()? as usize;
    let headers = r.take(headers_len)?;
    let (content_type, _) = content_type(&mut Reader::new(headers))?;
    if content_type != "application/vnd.wap.mms-message" {
        return Err("not_mms_push");
    }
    Ok(r.rest())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub transaction_id: String,
    pub from: Option<String>,
    pub subject: Option<String>,
    pub message_class: Option<String>,
    pub size: u64,
    /// Seconds: absolute Unix time, or relative to arrival.
    pub expiry: Option<Expiry>,
    pub location: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Expiry {
    At(u64),
    After(u64),
}

/// Parses an m-notification-ind.
pub fn parse_notification(pdu: &[u8]) -> Result<Notification, &'static str> {
    let mut r = Reader::new(pdu);
    let mut kind = None;
    let (mut transaction_id, mut from, mut subject, mut message_class) = (None, None, None, None);
    let (mut size, mut expiry, mut location) = (None, None, None);
    while r.remaining() > 0 {
        let field = r.u8()?;
        match field {
            0x8C => kind = Some(r.u8()?),
            0x98 => transaction_id = Some(r.text()?),
            0x89 => from = from_value(&mut r)?,
            0x96 => subject = Some(r.encoded_string()?),
            0x8A => message_class = Some(match r.peek()? {
                0x80 => { r.u8()?; "personal".into() }
                0x81 => { r.u8()?; "advertisement".into() }
                0x82 => { r.u8()?; "informational".into() }
                0x83 => { r.u8()?; "auto".into() }
                _ => r.text()?,
            }),
            0x8E => size = Some(r.long_integer()?),
            0x88 => {
                let len = r.value_length()?;
                let mut v = Reader::new(r.take(len)?);
                expiry = Some(match v.u8()? {
                    0x80 => Expiry::At(v.long_integer()?),
                    0x81 => Expiry::After(v.integer()?),
                    _ => return Err("invalid_mms_expiry"),
                });
            }
            0x83 => location = Some(r.text()?),
            0x80..=0xFF => r.skip_value()?,
            _ => return Err("invalid_mms_header"),
        }
    }
    if kind != Some(0x82) {
        return Err("not_mms_notification");
    }
    Ok(Notification {
        transaction_id: transaction_id.ok_or("mms_notification_without_transaction")?,
        from,
        subject,
        message_class,
        size: size.ok_or("mms_notification_without_size")?,
        expiry,
        location: location.ok_or("mms_notification_without_location")?,
    })
}

fn from_value(r: &mut Reader) -> Result<Option<String>, &'static str> {
    let len = r.value_length()?;
    let mut v = Reader::new(r.take(len)?);
    Ok(match v.u8()? {
        0x80 => Some(strip_address_type(v.encoded_string()?)),
        _ => None,
    })
}

/// "+8613800000000/TYPE=PLMN" → "+8613800000000".
fn strip_address_type(address: String) -> String {
    match address.find("/TYPE=") {
        Some(at) => address[..at].to_string(),
        None => address,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub content_type: String,
    pub charset: Option<u64>,
    pub name: Option<String>,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Retrieved {
    pub from: Option<String>,
    pub subject: Option<String>,
    pub date: Option<u64>,
    pub parts: Vec<Part>,
}

/// Parses an m-retrieve-conf.
pub fn parse_retrieve_conf(pdu: &[u8]) -> Result<Retrieved, &'static str> {
    let mut r = Reader::new(pdu);
    let mut kind = None;
    let (mut from, mut subject, mut date, mut status) = (None, None, None, None);
    loop {
        let field = r.u8()?;
        match field {
            0x8C => kind = Some(r.u8()?),
            0x89 => from = from_value(&mut r)?,
            0x96 => subject = Some(r.encoded_string()?),
            0x85 => date = Some(r.long_integer()?),
            0x99 => status = Some(r.u8()?),
            0x84 => {
                if kind != Some(0x84) {
                    return Err("not_mms_retrieve_conf");
                }
                if status.is_some_and(|s| s != 0x80) {
                    return Err("mms_retrieve_failed");
                }
                let (media, params) = content_type(&mut r)?;
                let parts = if media.starts_with("application/vnd.wap.multipart.") || media.starts_with("multipart/") {
                    multipart(r.rest())?
                } else {
                    vec![Part { content_type: media, charset: params.charset, name: params.name, data: r.rest().to_vec() }]
                };
                return Ok(Retrieved { from, subject, date, parts });
            }
            0x80..=0xFF => r.skip_value()?,
            _ => return Err("invalid_mms_header"),
        }
    }
}

fn multipart(body: &[u8]) -> Result<Vec<Part>, &'static str> {
    let mut r = Reader::new(body);
    let count = r.uintvar()?;
    let mut parts = Vec::new();
    for _ in 0..count {
        let headers_len = r.uintvar()? as usize;
        let data_len = r.uintvar()? as usize;
        let mut h = Reader::new(r.take(headers_len)?);
        let (content_type, params) = content_type(&mut h)?;
        let mut name = params.name;
        while h.remaining() > 0 {
            let field = h.u8()?;
            if field >= 0x80 {
                match field & 0x7F {
                    // Content-Location, then Content-ID: a name when the type gave none.
                    0x0E => { let v = h.text()?; name.get_or_insert(v); }
                    0x40 => { let v = h.text()?; name.get_or_insert(v.trim_matches(['<', '>']).to_string()); }
                    _ => h.skip_value()?,
                }
            } else {
                // Application header: token text (its first byte already read), then a text value.
                h.cstring_from(field)?;
                h.skip_value()?;
            }
        }
        parts.push(Part { content_type, charset: params.charset, name, data: r.take(data_len)?.to_vec() });
    }
    Ok(parts)
}

#[derive(Default)]
struct Params {
    charset: Option<u64>,
    name: Option<String>,
}

fn content_type(r: &mut Reader) -> Result<(String, Params), &'static str> {
    let first = r.peek()?;
    if first >= 0x80 {
        r.u8()?;
        return Ok((well_known_media(first & 0x7F)?, Params::default()));
    }
    if first >= 32 {
        return Ok((r.text()?, Params::default()));
    }
    let len = r.value_length()?;
    let mut v = Reader::new(r.take(len)?);
    let media = match v.peek()? {
        b if b >= 0x80 => { v.u8()?; well_known_media(b & 0x7F)? }
        b if b >= 32 => v.text()?,
        _ => well_known_media(v.long_integer()?.try_into().map_err(|_| "invalid_content_type")?)?,
    };
    let mut params = Params::default();
    while v.remaining() > 0 {
        let token = v.peek()?;
        if token >= 0x80 {
            v.u8()?;
            match token & 0x7F {
                0x01 => params.charset = Some(v.integer()?),
                // name, filename (WSP 1.1 and 1.4 numbering)
                0x05 | 0x06 | 0x17 | 0x18 => { let n = v.text()?; params.name.get_or_insert(n); }
                _ => v.skip_value()?,
            }
        } else {
            let key = v.text()?.to_ascii_lowercase();
            if key == "name" || key == "filename" {
                let n = v.text()?;
                params.name.get_or_insert(n);
            } else {
                v.skip_value()?;
            }
        }
    }
    Ok((media, params))
}

fn well_known_media(code: u8) -> Result<String, &'static str> {
    Ok(match code {
        0x00 => "*/*",
        0x01 => "text/*",
        0x02 => "text/html",
        0x03 => "text/plain",
        0x06 => "text/x-vCalendar",
        0x07 => "text/x-vCard",
        0x0C => "multipart/mixed",
        0x0F => "multipart/alternative",
        0x1D => "image/gif",
        0x1E => "image/jpeg",
        0x1F => "image/tiff",
        0x20 => "image/png",
        0x21 => "image/vnd.wap.wbmp",
        0x23 => "application/vnd.wap.multipart.mixed",
        0x26 => "application/vnd.wap.multipart.alternative",
        0x27 => "application/xml",
        0x28 => "text/xml",
        0x33 => "application/vnd.wap.multipart.related",
        0x3E => "application/vnd.wap.mms-message",
        _ => return Err("unknown_wsp_content_type"),
    }
    .to_string())
}

/// An m-acknowledge-ind for a retrieved message (OMA-MMS-ENC 6.4), MMS version 1.2.
pub fn acknowledge(transaction_id: &str) -> Vec<u8> {
    let mut pdu = vec![0x8C, 0x85, 0x98];
    pdu.extend(transaction_id.as_bytes());
    pdu.extend([0x00, 0x8D, 0x92]);
    pdu
}

/// Text of a part or header in the given IANA MIBenum charset; unknown charsets read as UTF-8.
pub fn decode_text(bytes: &[u8], charset: Option<u64>) -> String {
    let label = match charset {
        Some(3) => "us-ascii",
        Some(4) => "iso-8859-1",
        Some(1000 | 1013) => "utf-16be",
        Some(1014) => "utf-16le",
        Some(1015) => "utf-16",
        Some(113 | 2025) => "gbk",
        Some(114) => "gb18030",
        Some(2026) => "big5",
        Some(17) => "shift_jis",
        Some(18) => "euc-jp",
        Some(36 | 38) => "euc-kr",
        _ => "utf-8",
    };
    let encoding = encoding_rs::Encoding::for_label(label.as_bytes()).unwrap_or(encoding_rs::UTF_8);
    let (text, _, _) = encoding.decode(bytes);
    text.trim_end_matches('\0').to_string()
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }
    fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }
    fn rest(&mut self) -> &'a [u8] {
        let rest = &self.bytes[self.at..];
        self.at = self.bytes.len();
        rest
    }
    fn peek(&self) -> Result<u8, &'static str> {
        self.bytes.get(self.at).copied().ok_or("truncated_pdu")
    }
    fn u8(&mut self) -> Result<u8, &'static str> {
        let b = self.peek()?;
        self.at += 1;
        Ok(b)
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let end = self.at.checked_add(n).filter(|end| *end <= self.bytes.len()).ok_or("truncated_pdu")?;
        let slice = &self.bytes[self.at..end];
        self.at = end;
        Ok(slice)
    }
    fn uintvar(&mut self) -> Result<u64, &'static str> {
        let mut value = 0u64;
        for _ in 0..5 {
            let b = self.u8()?;
            value = (value << 7) | u64::from(b & 0x7F);
            if b & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("invalid_uintvar")
    }
    fn value_length(&mut self) -> Result<usize, &'static str> {
        match self.u8()? {
            n @ 0..=30 => Ok(n as usize),
            31 => Ok(self.uintvar()? as usize),
            _ => Err("invalid_value_length"),
        }
    }
    fn long_integer(&mut self) -> Result<u64, &'static str> {
        let len = self.u8()? as usize;
        if !(1..=8).contains(&len) {
            return Err("invalid_long_integer");
        }
        Ok(self.take(len)?.iter().fold(0, |v, b| (v << 8) | u64::from(*b)))
    }
    fn integer(&mut self) -> Result<u64, &'static str> {
        if self.peek()? >= 0x80 {
            Ok(u64::from(self.u8()? & 0x7F))
        } else {
            self.long_integer()
        }
    }
    fn cstring_from(&mut self, first: u8) -> Result<String, &'static str> {
        let mut bytes = vec![first];
        if first != 0 {
            loop {
                match self.u8()? {
                    0 => break,
                    b => bytes.push(b),
                }
            }
        } else {
            bytes.clear();
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
    /// Text-string or quoted-string, without the quote prefix.
    fn text(&mut self) -> Result<String, &'static str> {
        let first = self.u8()?;
        if first == 0x7F || first == b'"' {
            let next = self.u8()?;
            return self.cstring_from(next);
        }
        self.cstring_from(first)
    }
    fn encoded_string(&mut self) -> Result<String, &'static str> {
        let first = self.peek()?;
        if first > 31 {
            return self.text();
        }
        let len = self.value_length()?;
        let mut v = Reader::new(self.take(len)?);
        let charset = v.integer()?;
        let raw = v.rest();
        let raw = raw.strip_prefix(&[0x7F]).unwrap_or(raw);
        Ok(decode_text(raw, Some(charset)))
    }
    /// Skips one header value of any type using the generic WSP value rules.
    fn skip_value(&mut self) -> Result<(), &'static str> {
        match self.peek()? {
            0..=30 | 31 => {
                let len = self.value_length()?;
                self.take(len)?;
            }
            0x80..=0xFF => {
                self.u8()?;
            }
            _ => {
                self.text()?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// A notification as a carrier sends it: WSP push in an 8-bit SMS with a port header.
    fn notification_pdu() -> Vec<u8> {
        let mut pdu = vec![0x8C, 0x82, 0x98];
        pdu.extend(b"T123abc\0");
        pdu.extend([0x8D, 0x92]);
        // From: value-length, address-present, "+8613800138000/TYPE=PLMN"
        let from = b"+8613800138000/TYPE=PLMN\0";
        pdu.extend([0x89, (from.len() + 1) as u8, 0x80]);
        pdu.extend(from);
        // Subject in UTF-8 with charset: value-length, 0xEA (106), text
        let subject = "账单".as_bytes();
        pdu.extend([0x96, (subject.len() + 2) as u8, 0xEA]);
        pdu.extend(subject);
        pdu.push(0);
        pdu.extend([0x8A, 0x80, 0x8E, 0x02, 0xA0, 0x00]); // personal, 40960 bytes
        pdu.extend([0x88, 0x05, 0x81, 0x03, 0x02, 0xA3, 0x00]); // relative 172800 s
        pdu.extend(b"\x83http://mmsc.example/x?id=1\0");
        pdu
    }

    fn sms_with(port_header: bool, concat: Option<(u8, u8, u8)>, ud: &[u8], sender: &str) -> Vec<u8> {
        let mut sms = hex("0891683108200105F0");
        sms.push(if port_header || concat.is_some() { 0x44 } else { 0x04 });
        let digits: Vec<u8> = sender.bytes().map(|b| b - b'0').collect();
        sms.push(digits.len() as u8);
        sms.push(0xA1);
        for pair in digits.chunks(2) {
            sms.push(pair[0] | (pair.get(1).copied().unwrap_or(0xF) << 4));
        }
        sms.extend([0x00, 0x04]);
        sms.extend(hex("62017251108023")); // 26-10-27 15:01:08 +8h
        let mut udh = Vec::new();
        if port_header {
            udh.extend([0x05, 0x04, 0x0B, 0x84, 0x23, 0xF0]);
        }
        if let Some((r, t, s)) = concat {
            udh.extend([0x00, 0x03, r, t, s]);
        }
        let mut user_data = Vec::new();
        if !udh.is_empty() {
            user_data.push(udh.len() as u8);
            user_data.extend(udh);
        }
        user_data.extend(ud);
        sms.push(user_data.len() as u8);
        sms.extend(user_data);
        sms
    }

    fn push(body: &[u8]) -> Vec<u8> {
        let mut p = vec![0x01, 0x06, 0x01, 0xBE];
        p.extend(body);
        p
    }

    #[test]
    fn a_carrier_notification_sms_yields_the_download_details() {
        let sms = sms_with(true, None, &push(&notification_pdu()), "1068865523108959");
        let deliver = parse_deliver(&sms).unwrap();
        assert_eq!(deliver.sender, "1068865523108959");
        assert_eq!(deliver.timestamp, [26, 10, 27, 15, 1, 8, 32]);
        assert!(deliver.is_wap_push());
        let n = parse_notification(wap_push_mms_body(&deliver.data).unwrap()).unwrap();
        assert_eq!(n.transaction_id, "T123abc");
        assert_eq!(n.from.as_deref(), Some("+8613800138000"));
        assert_eq!(n.subject.as_deref(), Some("账单"));
        assert_eq!(n.message_class.as_deref(), Some("personal"));
        assert_eq!(n.size, 40960);
        assert_eq!(n.expiry, Some(Expiry::After(172800)));
        assert_eq!(n.location, "http://mmsc.example/x?id=1");
    }

    #[test]
    fn concatenated_and_textual_pushes_keep_their_parts() {
        let sms = sms_with(true, Some((7, 2, 1)), b"part one", "10010");
        let deliver = parse_deliver(&sms).unwrap();
        assert_eq!(deliver.concat, Some((7, 2, 1)));
        assert_eq!(deliver.data, b"part one");
        let mut textual = vec![0x01, 0x06, 0x20];
        textual.extend(b"application/vnd.wap.mms-message\0");
        textual.extend(b"BODY");
        assert_eq!(wap_push_mms_body(&textual).unwrap(), b"BODY");
        assert_eq!(wap_push_mms_body(&push(b"x")[..2]), Err("truncated_pdu"));
        let mut other = vec![0x01, 0x06, 0x01, 0xAE];
        other.extend(b"x");
        assert!(wap_push_mms_body(&other).is_err());
    }

    #[test]
    fn ordinary_and_negative_time_zone_messages_are_not_pushes() {
        let mut sms = sms_with(false, None, b"hi", "10010");
        let scts_at = sms.len() - 2 - 1 - 7;
        sms[scts_at + 6] = 0x4A; // sign bit set: -6h (24 quarter hours)
        let deliver = parse_deliver(&sms).unwrap();
        assert!(!deliver.is_wap_push());
        assert_eq!(deliver.timestamp[6], -24);
        let mut seven_bit = sms_with(false, None, b"", "10010");
        let dcs_at = seven_bit.len() - 1 - 7 - 1;
        seven_bit[dcs_at] = 0x00;
        assert_eq!(parse_deliver(&seven_bit).unwrap().data, Vec::<u8>::new());
        assert!(parse_deliver(&[0x00, 0x01]).is_err());
    }

    #[test]
    fn notifications_missing_what_a_download_needs_are_rejected() {
        let full = notification_pdu();
        let without_location = &full[..full.len() - 28];
        assert_eq!(parse_notification(without_location), Err("mms_notification_without_location"));
        let mut wrong_kind = full.clone();
        wrong_kind[1] = 0x84;
        assert_eq!(parse_notification(&wrong_kind), Err("not_mms_notification"));
    }

    fn gbk_content_type() -> Vec<u8> {
        let mut value = vec![0x83, 0x81, 0x02, 0x07, 0xE9, 0x85];
        value.extend(b"gbk.txt\0");
        let mut ct = vec![value.len() as u8];
        ct.extend(value);
        ct
    }

    fn retrieve(status: Option<u8>) -> Vec<u8> {
        let mut pdu = vec![0x8C, 0x84, 0x98];
        pdu.extend(b"T1\0");
        pdu.extend([0x8D, 0x92]);
        if let Some(status) = status {
            pdu.extend([0x99, status]);
        }
        pdu.extend([0x85, 0x04, 0x6A, 0x00, 0x00, 0x00]);
        pdu.extend(b"\x96Hello\0");
        // multipart/related; type=application/smil; start=<smil>
        let mut ct = vec![0xB3, 0x89];
        ct.extend(b"application/smil\0");
        ct.push(0x8A);
        ct.extend(b"<smil>\0");
        pdu.push(0x84);
        pdu.push(ct.len() as u8);
        pdu.extend(ct);
        let entries: Vec<(Vec<u8>, Vec<u8>, Vec<u8>)> = vec![
            // text/plain; charset=utf-8; Content-Location: text.txt
            (vec![0x03, 0x83, 0x81, 0xEA], b"\x8Etext.txt\0".to_vec(), "你好 MMS".as_bytes().to_vec()),
            // image/jpeg with Content-ID
            (vec![0x9E], b"\xC0\"<img1>\0".to_vec(), vec![0xFF, 0xD8, 0xFF, 0xD9]),
            // text in GBK with name parameter, plus an application header
            // text/plain; charset=GBK (2025, a long integer); name=gbk.txt, plus an application header
            (gbk_content_type(), b"X-Extra\0yes\0".to_vec(), vec![0xC4, 0xE3, 0xBA, 0xC3]),
        ];
        let mut body = vec![entries.len() as u8];
        for (ct, headers, data) in entries {
            let mut all = ct;
            all.extend(headers);
            body.push(all.len() as u8);
            body.push(data.len() as u8);
            body.extend(all);
            body.extend(data);
        }
        pdu.extend(body);
        pdu
    }

    #[test]
    fn a_retrieved_message_yields_its_text_and_media_parts() {
        let r = parse_retrieve_conf(&retrieve(Some(0x80))).unwrap();
        assert_eq!(r.subject.as_deref(), Some("Hello"));
        assert_eq!(r.date, Some(0x6A00_0000));
        assert_eq!(r.parts.len(), 3);
        assert_eq!(r.parts[0].content_type, "text/plain");
        assert_eq!(r.parts[0].name.as_deref(), Some("text.txt"));
        assert_eq!(decode_text(&r.parts[0].data, r.parts[0].charset), "你好 MMS");
        assert_eq!(r.parts[1].content_type, "image/jpeg");
        assert_eq!(r.parts[1].name.as_deref(), Some("img1"));
        assert_eq!(r.parts[1].data, [0xFF, 0xD8, 0xFF, 0xD9]);
        assert_eq!(r.parts[2].name.as_deref(), Some("gbk.txt"));
        assert_eq!(decode_text(&r.parts[2].data, r.parts[2].charset), "你好");
    }

    #[test]
    fn a_failed_retrieval_is_an_error() {
        assert_eq!(parse_retrieve_conf(&retrieve(Some(0xE0))), Err("mms_retrieve_failed"));
        assert!(parse_retrieve_conf(&retrieve(None)).is_ok());
    }

    #[test]
    fn the_acknowledgement_names_the_transaction() {
        assert_eq!(acknowledge("T1"), [0x8C, 0x85, 0x98, b'T', b'1', 0x00, 0x8D, 0x92]);
    }
}
