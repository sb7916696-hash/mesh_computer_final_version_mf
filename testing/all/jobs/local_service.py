import urllib.request
from common import who, spend
spend(6); print("service says", urllib.request.urlopen("http://127.0.0.1:18791/", timeout=20).read().decode()); who()
