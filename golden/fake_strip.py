"""Fake Tuya Razer strip (UDP, 127.0.0.1). Usage: fake_strip.py [port] [local_key16]
Logs each decoded 0x10 colour frame as a JSON line; exits with code 3 on segCount > 16."""
import os, sys, socket, struct, hmac, hashlib, json
from cryptography.hazmat.primitives.ciphers.aead import AESGCM

FIXED_KEY = bytes.fromhex("6f36045d84b042e01e29b7c819e37cf7")
HDR, TAIL = bytes.fromhex("00006699"), bytes.fromhex("00009966")
DEV_CRC = bytes.fromhex("7bbc38e6")
CTRL_CRC = bytes.fromhex("acc3ba9b")

def ctr_ct(data, nonce, key):
    return AESGCM(key).encrypt(nonce, data, None)[:-16]

def parse(data, key):
    """Validate framing and decrypt. Returns (type, seq, crc_in_aad, nonce, plaintext)."""
    if data[:4] != HDR or data[-4:] != TAIL: raise ValueError("bad header/tail")
    a, nonce = data[4:26], data[26:38]
    n = struct.unpack(">I", data[42:46])[0]
    if len(data) != 66 + n: raise ValueError("length mismatch")
    if struct.unpack(">I", a[14:18])[0] != len(data): raise ValueError("AAD length field != frame length")
    if struct.unpack(">I", a[18:22])[0] != 1: raise ValueError("frames != 1")
    if a[:2] != b"\0\0": raise ValueError("AAD prefix")
    ct, tag = data[46:46+n], data[46+n:-4]
    if len(tag) != 16: raise ValueError("tag length")
    pt = AESGCM(key).decrypt(nonce, ct + tag, a)  # raises InvalidTag
    return struct.unpack(">I", a[6:10])[0], struct.unpack(">I", a[2:6])[0], a[10:14], nonce, pt

def build(type_, seq, payload, key, crc_in_aad, nonce):
    a = b"\0\0" + struct.pack(">I", seq) + struct.pack(">I", type_) + crc_in_aad + \
        struct.pack(">I", 42 + len(payload) + 24) + struct.pack(">I", 1)
    ct_tag = AESGCM(key).encrypt(nonce, payload, a)
    return HDR + a + nonce + DEV_CRC + struct.pack(">I", len(payload)) + ct_tag[:-16] + ct_tag[-16:] + TAIL

def strip_reply(type5_frame, local_key, rndB, nonce, seq):
    """Strip side of handshake. Returns (type6_frame, session_key, neg_key, token, rnd)."""
    typ, _, _, _, pt = parse(type5_frame, FIXED_KEY)
    assert typ == 5 and len(pt) == 36 and pt[:4] == b"\0" * 4
    token, rnd = pt[4:20], pt[20:36]
    neg_key = ctr_ct(token, token[:12], local_key)
    session_key = ctr_ct(bytes(x ^ y for x, y in zip(rnd, rndB)), rnd[:12], neg_key)
    body = rndB + hmac.new(neg_key, rnd, hashlib.sha256).digest() + \
        hmac.new(neg_key, session_key, hashlib.sha256).digest()
    return build(6, seq, body, neg_key, DEV_CRC, nonce), session_key, neg_key, token, rnd

def decode_colour(pt):
    if len(pt) < 4 or pt[0] != 0: raise ValueError("bad colour header")
    n = pt[1]
    need = 2 + 6 * n + 2
    if len(pt) < need: raise ValueError("short payload")
    cols = [list(struct.unpack(">HHH", pt[2+6*i:8+6*i])) for i in range(n)]
    seg = struct.unpack(">H", pt[2+6*n:need])[0]
    mapping = list(pt[need:])
    if len(mapping) != seg: raise ValueError("segCount != mapping length")
    if any(m < 1 or m > n for m in mapping): raise ValueError("mapping index out of range")
    for h, s, v in cols:
        if h > 359 or s > 1000 or v > 1000: raise ValueError("HSV out of range")
    return n, cols, seg, mapping

def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 40001
    local_key = (sys.argv[2] if len(sys.argv) > 2 else os.environ.get("LSC_KEY", "0123456789abcdef")).encode()
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.bind(("127.0.0.1", port))
    print(json.dumps({"event": "listening", "port": port}), flush=True)
    session_key, rseq = None, 1
    while True:
        data, addr = s.recvfrom(4096)
        try:
            if len(data) > 46 and struct.unpack(">I", data[10:14])[0] == 5:
                rep, session_key, *_ = strip_reply(data, local_key, os.urandom(16), os.urandom(12), rseq)
                rseq += 1
                s.sendto(rep, addr)
                print(json.dumps({"event": "handshake_ok"}), flush=True)
                continue
            if session_key is None: raise ValueError("colour frame before handshake")
            typ, seq, crc, nonce, pt = parse(data, session_key)
            if typ != 0x10: raise ValueError(f"unexpected type {typ}")
            n, cols, seg, mapping = decode_colour(pt)
            print(json.dumps({"event": "colour", "seq": seq, "crc": crc.hex(), "nonce": nonce.hex(),
                              "colours_hsv": cols, "segments": seg, "mapping": mapping}), flush=True)
            if seg > 16:
                print(json.dumps({"event": "HANG", "segments": seg}), flush=True)
                sys.exit(3)
        except SystemExit: raise
        except Exception as e:
            print(json.dumps({"event": "invalid", "error": repr(e)}), flush=True)

if __name__ == "__main__":
    main()
