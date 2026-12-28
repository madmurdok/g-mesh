
class T:
    def y(self) -> int:
        return 1
    def call_y(self) -> int:
        return self.y() + T.y(self) + y()

def y() -> int:
    return 2

def local() -> int:
    return y()
