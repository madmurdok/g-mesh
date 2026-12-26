# scripts/release-smoke.sh's GDScript input - see
# scripts/release-smoke-fixture/README.md for why this exists and why it is
# shaped this way. GDScript's plugin is optional (not in the main archive), so
# only the plugin-asset leg indexes this file.
#
# add and double mirror plugins/typescript/conformance/project/src/math.ts: two
# functions in one file, the second calling the first.


func add(a, b):
	return a + b


func double(n):
	return add(n, n)
