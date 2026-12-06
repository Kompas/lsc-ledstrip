"""Prototype of the Tuya 'Razer Chroma' UDP protocol (port 40001), after fu-raz/signalrgb-tuya-razer."""
import os, socket, struct, zlib, hmac, hashlib, time, sys, json, colorsys
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

PORT = 40001
FIXED_KEY = bytes.fromhex("6f36045d84b042e01e29b7c819e37cf7")
HDR, TAIL = bytes.fromhex("00006699"), bytes.fromhex("00009966")
DEV_ID = "bf9a44fcc06e3677cdgltz"
BCAST = os.environ.get("LSC_IP", "192.168.1.50")  # the strip only answers unicast
LOCAL_KEY = os.environ["LSC_KEY"].encode()

def ctr_gcm_ct(data, nonce, key):
    """Ciphertext part of AES-GCM without tag (= CTR with counter starting at 2)."""
    ct_tag = AESGCM(key).encrypt(nonce, data, None)
    return ct_tag[:-16]

def crc_bytes(ident: str, extra=b""):
    b = ident.encode().ljust(25, b"\0") + b"\0" + extra
    return struct.pack(">I", zlib.crc32(b))

CTRL_UUID = "420691337420b00b"
CTRL_CRC = crc_bytes(CTRL_UUID)
DEV_CRC = crc_bytes(DEV_ID, CTRL_CRC)
seq = 1
def aad(type_, crc, data_len, frames):
    global seq
    a = b"\0\0" + struct.pack(">I", seq) + struct.pack(">I", type_) + crc + struct.pack(">I", 42 + data_len) + struct.pack(">I", frames)
    seq += 1
    return a

def frame(type_, payload, key, crc_in_aad, dev_crc):
    nonce = os.urandom(12)
    a = aad(type_, crc_in_aad, len(payload) + 24, 1)
    ct_tag = AESGCM(key).encrypt(nonce, payload, a)
    ct, tag = ct_tag[:-16], ct_tag[-16:]
    return HDR + a + nonce + dev_crc + struct.pack(">I", len(ct)) + ct + tag + TAIL

def sock():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)
    s.bind(("", PORT))
    s.settimeout(1.0)
    return s

def negotiate(s, tries=5):
    token, rnd = os.urandom(16), os.urandom(16)
    neg_key = ctr_gcm_ct(token, token[:12], LOCAL_KEY)
    for t in range(tries):
        pkt = frame(5, b"\0\0\0\0" + token + rnd, FIXED_KEY, CTRL_CRC, DEV_CRC)
        s.sendto(pkt, (BCAST, PORT))
        end = time.time() + 3
        while time.time() < end:
            try: data, addr = s.recvfrom(2048)
            except socket.timeout: continue
            if data[:4] != HDR or data[-4:] != TAIL: continue
            typ = struct.unpack(">I", data[10:14])[0]
            print(f"  rx from {addr[0]} type {typ} len {len(data)} crc {data[14:18].hex()}")
            if typ != 6: continue
            a, nonce = data[4:26], data[26:38]
            n = struct.unpack(">I", data[42:46])[0]
            ct, tag = data[46:46+n], data[46+n:-4]
            try:
                pt = AESGCM(neg_key).decrypt(nonce, ct + tag, a)
            except Exception as e:
                print("  decrypt failed (wrong local key?)", e); continue
            rndB, rnd_hmac, sk_hmac = pt[:16], pt[16:48], pt[48:]
            assert hmac.new(neg_key, rnd, hashlib.sha256).digest() == rnd_hmac, "rnd hmac mismatch"
            token2 = bytes(x ^ y for x, y in zip(rnd, rndB))
            session_key = ctr_gcm_ct(token2, rnd[:12], neg_key)
            assert hmac.new(neg_key, session_key, hashlib.sha256).digest() == sk_hmac, "session hmac mismatch"
            print("  SESSION OK")
            return session_key
        print(f"  attempt {t+1}: no response")
    return None

def hsv_hex(rgb, mode16=True):
    h, s, v = colorsys.rgb_to_hsv(*[c/255 for c in rgb])
    return struct.pack(">HHH", round(h*360) % 360, round(s*1000), round(v*1000))

def colour_payload(colours, mapping):
    """colours: list of rgb; mapping: per segment a 1-based colour index."""
    return bytes([0, len(colours)]) + b"".join(hsv_hex(c) for c in colours) + struct.pack(">H", len(mapping)) + bytes(mapping)

def send_colours(s, session_key, colours, mapping):
    s.sendto(frame(0x10, colour_payload(colours, mapping), session_key, CTRL_CRC, DEV_CRC), (BCAST, PORT))

if __name__ == "__main__":
    print("ctrl crc", CTRL_CRC.hex(), "dev crc", DEV_CRC.hex())
    s = sock()
    sk = negotiate(s)
    if sk:
        open("session.json", "w").write(json.dumps({"sk": sk.hex()}))
