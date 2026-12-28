
from pkg.a import y, T
from pkg import a

def use_free() -> int:
    return y() + a.y()

def use_members(t: T) -> int:
    return T.y(t)
