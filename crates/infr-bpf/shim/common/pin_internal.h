// Build-time shim, placed ahead of OBI's own <common/pin_internal.h> on the include path.
//
// OBI marks maps it wants to share between its eBPF objects with a private pinning
// value (100), which its Go loader turns into process-local shared maps. libbpf only
// accepts pinning values 0 and 1 and refuses to open an object that carries any other.
// We load a single OBI object, so there is nothing to share and "no pinning" is
// equivalent. Loading several OBI objects that share maps would need map reuse instead.
#pragma once

enum { OBI_PIN_INTERNAL = 0 };
