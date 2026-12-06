"""Generate deterministic golden vectors from reference/razer.py. Never touches the network."""
import os, sys, json, hashlib, struct, hmac
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "reference")); sys.path.insert(0, HERE)
KEY = "0123456789abcdef"
os.environ["LSC_KEY"] = KEY
import razer, fake_strip as fs

def det(label):
    c = [0]
    def urandom(n):
        out = b""
        while len(out) < n:
            out += hashlib.sha256(f"{label}/{c[0]}".encode()).digest(); c[0] += 1
        return out[:n]
    return urandom

def use(label):
    os.urandom = det(label); razer.os.urandom = os.urandom; razer.seq = 1

class FakeSock:
    """Plays the strip for razer.negotiate (no network)."""
    def __init__(self, rndB, nonce): self.rndB, self.nonce, self.reply = rndB, nonce, None
    def sendto(self, pkt, addr):
        self.sent = pkt
        self.reply, self.sk, self.neg, self.token, self.rnd = fs.strip_reply(pkt, razer.LOCAL_KEY, self.rndB, self.nonce, 1)
    def recvfrom(self, n): return self.reply, ("0.0.0.0", 0)

out = {"local_key_ascii": KEY, "fixed_key": razer.FIXED_KEY.hex(),
       "ctrl_crc": razer.CTRL_CRC.hex(), "dev_crc": razer.DEV_CRC.hex()}
assert out["ctrl_crc"] == "acc3ba9b" and out["dev_crc"] == "7bbc38e6"
print("ctrl_crc", out["ctrl_crc"], "dev_crc", out["dev_crc"])

# handshake: run razer.negotiate itself against the simulated strip
use("handshake")
rndB, rnonce = det("strip-rndB")(16), det("strip-nonce")(12)
fsock = FakeSock(rndB, rnonce)
orig_print, razer.print = print, (lambda *a, **k: None)
sk = razer.negotiate(fsock)
assert sk is not None and sk == fsock.sk
use("handshake")  # replay the same urandom stream to capture token/rnd as razer drew them
token, rnd = os.urandom(16), os.urandom(16)
assert (token, rnd) == (fsock.token, fsock.rnd)
neg_key = razer.ctr_gcm_ct(token, token[:12], razer.LOCAL_KEY)
assert neg_key == fsock.neg
pt6 = fs.parse(fsock.reply, neg_key)[4]
assert pt6[:16] == rndB
assert hmac.new(neg_key, rnd, hashlib.sha256).digest() == pt6[16:48]
assert hmac.new(neg_key, sk, hashlib.sha256).digest() == pt6[48:]
t5 = fsock.sent
typ, seq, crc, n5, pt5 = fs.parse(t5, razer.FIXED_KEY)
assert typ == 5 and pt5 == b"\0"*4 + token + rnd
out["handshake"] = {
    "token": token.hex(), "rnd": rnd.hex(), "neg_key": neg_key.hex(),
    "type5": {"seq": seq, "nonce": n5.hex(), "plaintext": pt5.hex(), "frame": t5.hex()},
    "type6": {"seq": 1, "rndB": rndB.hex(), "nonce": rnonce.hex(), "aad_crc": razer.DEV_CRC.hex(),
              "hmac_rnd": pt6[16:48].hex(), "hmac_session": pt6[48:].hex(),
              "plaintext": pt6.hex(), "frame": fsock.reply.hex()},
    "session_key": sk.hex()}

# colour frames
cases = [
 ("a_single_colour", [(255, 0, 0)], [1]*16),
 ("b_rgbw_blocks", [(255,0,0),(0,255,0),(0,0,255),(255,255,255)], [1]*4+[2]*4+[3]*4+[4]*4),
 ("c_rainbow16", [tuple(round(x*255) for x in __import__("colorsys").hsv_to_rgb(i/16, 1, 1)) for i in range(16)], list(range(1, 17))),
 ("d_black_plus_dim_blue_seg10", [(0,0,0),(0,0,90)], [2 if i == 10 else 1 for i in range(1, 17)]),
]
out["colour_frames"] = []
for i, (name, cols, mapping) in enumerate(cases):
    nonce, seqv = det("colour-nonce/"+name)(12), 100 + i
    os.urandom = razer.os.urandom = lambda n, _x=nonce: _x
    razer.seq = seqv
    payload = razer.colour_payload(cols, mapping)
    f = razer.frame(0x10, payload, sk, razer.CTRL_CRC, razer.DEV_CRC)
    t, sq, c, nn, p = fs.parse(f, sk)
    assert (t, sq, nn, p) == (0x10, seqv, nonce, payload)
    fs.decode_colour(p)
    out["colour_frames"].append({"name": name, "rgb": [list(c_) for c_ in cols], "mapping": mapping,
        "seq": seqv, "nonce": nonce.hex(), "session_key": sk.hex(), "aad_crc": razer.CTRL_CRC.hex(),
        "payload": payload.hex(), "frame": f.hex()})

vals = range(0, 256, 17)
out["hsv_sweep"] = [[r, g, b, razer.hsv_hex((r, g, b)).hex()] for r in vals for g in vals for b in vals]
assert len(out["hsv_sweep"]) == 4096
with open(os.path.join(HERE, "vectors.json"), "w") as fh:
    json.dump(out, fh, indent=1, sort_keys=True); fh.write("\n")
orig_print("wrote vectors.json")
