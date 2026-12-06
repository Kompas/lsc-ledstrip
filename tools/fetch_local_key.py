"""Fetch Tuya local keys for the strips via the Smart Life (Home Assistant style) QR login.

First run:  python fetch_local_key.py login <SMART_LIFE_USER_CODE>
            -> writes qr.png; scan it in Smart Life (scan icon on Home). Tokens are stored in
               ~/.config/lsc-ledstrip/tuya_login.json (0600) and refreshed automatically.
Later:      python fetch_local_key.py keys   -> prints device id, name, IP and local key length;
            with --show it prints the key itself (do not paste it anywhere public).
Needs: pip install tuya-device-sharing-sdk qrcode pillow
"""
import json, os, sys, time
from pathlib import Path
from tuya_sharing import LoginControl, Manager, SharingTokenListener

CLIENT_ID, SCHEMA = "HA_3y9q4ak7g4ephrvke", "haauthorize"
STORE = Path.home() / ".config/lsc-ledstrip/tuya_login.json"

def save(info):
    STORE.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    STORE.write_text(json.dumps(info)); os.chmod(STORE, 0o600)

def login(user_code):
    import qrcode
    lc = LoginControl()
    r = lc.qr_code(CLIENT_ID, SCHEMA, user_code)
    if not r.get("success"): sys.exit(f"QR request failed: {r}")
    token = r["result"]["qrcode"]
    qrcode.make(f"tuyaSmart--qrLogin?token={token}").save("qr.png")
    print("qr.png written; scan it in Smart Life within ~5 minutes", flush=True)
    for _ in range(100):
        time.sleep(3)
        ok, info = lc.login_result(token, CLIENT_ID, user_code)
        if ok:
            info["user_code"] = user_code; save(info); print("login OK"); return
    sys.exit("timeout")

def keys(show):
    info = json.loads(STORE.read_text())
    class L(SharingTokenListener):
        def update_token(self, t): info.update(t); save(info)
    tok = {k: info[k] for k in ("t", "uid", "expire_time", "access_token", "refresh_token")}
    m = Manager(CLIENT_ID, info["user_code"], info["terminal_id"], info["endpoint"], tok, L())
    m.update_device_cache()
    for d in m.device_map.values():
        key = d.local_key if show else f"<{len(d.local_key)} chars>"
        print(d.id, d.name, getattr(d, "ip", ""), key)

if __name__ == "__main__":
    if len(sys.argv) >= 3 and sys.argv[1] == "login": login(sys.argv[2])
    elif len(sys.argv) >= 2 and sys.argv[1] == "keys": keys("--show" in sys.argv)
    else: sys.exit(__doc__)
