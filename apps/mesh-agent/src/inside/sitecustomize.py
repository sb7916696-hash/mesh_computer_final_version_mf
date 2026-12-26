# Loaded by Python when Mesh runs it for another laptop. A server there is only
# ever visited by Mesh, from the same computer. Opened to the whole network it
# would have Windows ask for permission every time.
import sys


class _Inside:
    def find_spec(self, name, path=None, target=None):
        if name != "socket":
            return None
        sys.meta_path.remove(self)
        from importlib.util import find_spec
        spec = find_spec(name)
        load = spec.loader.exec_module

        def exec_module(module):
            load(module)
            plain = module.socket.bind

            def bind(self, address):
                if self.type == module.SOCK_STREAM and isinstance(address, tuple) and address[0] in ("", "0.0.0.0", "::"):
                    if self.family == module.AF_INET:
                        address = ("127.0.0.1",) + address[1:]
                    elif self.family == module.AF_INET6:
                        both = not self.getsockopt(module.IPPROTO_IPV6, module.IPV6_V6ONLY)
                        address = ("::ffff:127.0.0.1" if both else "::1",) + address[1:]
                return plain(self, address)

            module.socket.bind = bind

        spec.loader.exec_module = exec_module
        return spec


try:
    sys.meta_path.insert(0, _Inside())
    _here = __file__.replace("/", "\\").rsplit("\\", 1)[0].lower()
    sys.path[:] = [p for p in sys.path if p.replace("/", "\\").rstrip("\\").lower() != _here]
    # The one this stands in front of, when there is one.
    _own = sys.modules.pop("sitecustomize")
    try:
        import sitecustomize
    except ImportError:
        pass
    sys.modules.setdefault("sitecustomize", _own)
except Exception:
    pass
