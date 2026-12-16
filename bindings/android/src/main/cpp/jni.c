#include <jni.h>
#include <stdlib.h>
#include <string.h>
#include "openprox.h"

JNIEXPORT void JNICALL Java_org_openprox_OpenProx_release(JNIEnv *env, jclass cls, jint handle) {
    (void)env;
    (void)cls;
    opx_close((uint32_t)handle);
}

static void fail(JNIEnv *env, const char *reason) {
    jclass exception = (*env)->FindClass(env, "java/io/IOException");
    if (exception) (*env)->ThrowNew(env, exception, reason);
}

JNIEXPORT jbyteArray JNICALL Java_org_openprox_OpenProx_invoke(
    JNIEnv *env, jclass cls, jint handle, jstring op, jbyteArray data, jstring option
) {
    (void)cls;
    if (!op || !data || !option) { fail(env, "Missing argument"); return NULL; }
    jsize size = (*env)->GetArrayLength(env, data);
    uint8_t *buf = size ? malloc((size_t)size) : NULL;
    if (size && !buf) { fail(env, "Allocation failed"); return NULL; }
    if (size) (*env)->GetByteArrayRegion(env, data, 0, size, (jbyte *)buf);
    const char *name = (*env)->GetStringUTFChars(env, op, NULL);
    const char *opt = name ? (*env)->GetStringUTFChars(env, option, NULL) : NULL;
    jbyteArray result = NULL;
    if (name && opt) {
        opx_reply reply = opx_call((uint32_t)handle, name, buf, (size_t)size, opt);
        if (reply.value < 0) {
            char message[512];
            size_t n = reply.len < sizeof(message)-1 ? reply.len : sizeof(message)-1;
            memcpy(message, reply.data, n);
            message[n] = 0;
            fail(env, message);
        } else {
            uint32_t id = (uint32_t)reply.value;
            const jbyte header[4] = {(jbyte)(id >> 24), (jbyte)(id >> 16), (jbyte)(id >> 8), (jbyte)id};
            result = (*env)->NewByteArray(env, (jsize)reply.len + 4);
            if (result) {
                (*env)->SetByteArrayRegion(env, result, 0, 4, header);
                if (reply.len) (*env)->SetByteArrayRegion(env, result, 4, (jsize)reply.len, (const jbyte *)reply.data);
            } else if (id) opx_close(id);
        }
        (*env)->ReleaseStringUTFChars(env, option, opt);
        opx_free(reply);
    }
    if (name) (*env)->ReleaseStringUTFChars(env, op, name);
    free(buf);
    return result;
}
