"""Drive razer.py against fake_strip.py on localhost:40002 (no broadcast)."""
import os, sys, subprocess, socket, time
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "reference"))
os.environ["LSC_KEY"] = "0123456789abcdef"
import razer
razer.BCAST, razer.PORT = "127.0.0.1", 40002
p = subprocess.Popen([sys.executable, "-I", os.path.join(HERE, "fake_strip.py"), "40002"], stdout=subprocess.PIPE, text=True)
print("fake:", p.stdout.readline().strip())
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.settimeout(1.0)
sk = razer.negotiate(s)
assert sk
razer.send_colours(s, sk, [(255, 0, 0), (0, 0, 90)], [1]*8 + [2]*8)
print("fake:", p.stdout.readline().strip()); print("fake:", p.stdout.readline().strip())
razer.send_colours(s, sk, [(255, 0, 0)], [1]*17)
print("fake:", p.stdout.readline().strip()); print("fake:", p.stdout.readline().strip())
print("fake exit code:", p.wait(timeout=5))
