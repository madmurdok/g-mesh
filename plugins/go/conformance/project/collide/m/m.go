package m

func (s S) GetX() int { return s.X + X() }

func X() int { return 0 }

func (t T) Y() int { return 1 }

func (t T) CallY() int { return t.Y() + Y() }

func Y() int { return 2 }

func Local() int { return X() + Y() }
