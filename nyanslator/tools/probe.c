/* First boot test: the smallest native bridge. libnativebridge finds it,
 * reads NativeBridgeItf, refuses interface version 0 and says so in the log,
 * naming this library. That proves the load path, nothing more. */
struct NativeBridgeCallbacks {
    unsigned int version;
    void *functions[24];
};
__attribute__((visibility("default"))) struct NativeBridgeCallbacks NativeBridgeItf = { 0 };
