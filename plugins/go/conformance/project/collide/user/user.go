package user

import "github.com/example/app/collide/m"

func UseFree() int { return m.X() + m.Y() }

func UseMembers(t m.T, s m.S) int { return t.Y() + s.X }
