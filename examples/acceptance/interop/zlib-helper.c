/* zlib-helper — a real C library (zlib) behind a supervised subprocess.
 *
 * The interop acceptance project uses this the way a Zio program uses any
 * native library whose code is not trusted with the VM process: the
 * launcher spawns this executable through the jail, the program talks to
 * it over stdin/stdout pipes, and the library runs with exactly the
 * child's OS rights. No in-process FFI, no dlopen, no custom ABI.
 *
 * Protocol (deliberately dumb, so the Zio side can stay a byte stream):
 *   argv[1] = "compress" | "decompress"
 *   stdin   = the input bytes, read to EOF
 *   stdout  = 4-byte big-endian length of the payload, then the payload
 *
 * Build: cc -O2 -o zlib-helper zlib-helper.c -lz
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <zlib.h>

static int read_all(unsigned char **out, size_t *len) {
  size_t cap = 64 * 1024, used = 0;
  unsigned char *buf = malloc(cap);
  if (!buf) return -1;
  for (;;) {
    if (used == cap) {
      if (cap > (size_t)256 * 1024 * 1024) { free(buf); return -2; }
      cap *= 2;
      unsigned char *grown = realloc(buf, cap);
      if (!grown) { free(buf); return -1; }
      buf = grown;
    }
    size_t got = fread(buf + used, 1, cap - used, stdin);
    used += got;
    if (got == 0) break;
  }
  if (ferror(stdin)) { free(buf); return -3; }
  *out = buf;
  *len = used;
  return 0;
}

static int write_frame(const unsigned char *data, size_t len) {
  unsigned char head[4];
  head[0] = (unsigned char)(len >> 24);
  head[1] = (unsigned char)(len >> 16);
  head[2] = (unsigned char)(len >> 8);
  head[3] = (unsigned char)len;
  if (fwrite(head, 1, 4, stdout) != 4) return -1;
  if (len && fwrite(data, 1, len, stdout) != len) return -1;
  return fflush(stdout) == 0 ? 0 : -1;
}

int main(int argc, char **argv) {
  if (argc != 2) {
    fprintf(stderr, "usage: %s compress|decompress\n", argv[0]);
    return 2;
  }
  unsigned char *in = NULL;
  size_t in_len = 0;
  if (read_all(&in, &in_len) != 0) {
    fprintf(stderr, "zlib-helper: cannot read stdin\n");
    return 3;
  }
  if (strcmp(argv[1], "compress") == 0) {
    uLongf out_len = compressBound((uLong)in_len);
    unsigned char *out = malloc(out_len ? out_len : 1);
    if (!out) { free(in); return 4; }
    if (compress2(out, &out_len, in, (uLong)in_len, 6) != Z_OK) {
      fprintf(stderr, "zlib-helper: compress2 failed\n");
      free(in); free(out); return 5;
    }
    int rc = write_frame(out, (size_t)out_len);
    free(in); free(out);
    return rc == 0 ? 0 : 6;
  }
  if (strcmp(argv[1], "decompress") == 0) {
    /* stdin carries the same frame `compress` writes: 4-byte length then
     * the zlib stream. The decompressed size grows until uncompress
     * reports Z_OK; the zlib trailer supplies the real length. */
    if (in_len < 4) { free(in); return 7; }
    size_t z_len = ((size_t)in[0] << 24) | ((size_t)in[1] << 16) |
                   ((size_t)in[2] << 8) | (size_t)in[3];
    if (z_len + 4 > in_len) { free(in); return 7; }
    unsigned char *z = in + 4;
    if (z_len == 0) { free(in); return 7; }
    uLongf cap = (uLongf)(z_len * 4 + 1024);
    unsigned char *out = NULL;
    for (;;) {
      unsigned char *next = realloc(out, cap);
      if (!next) { free(out); free(in); return 4; }
      out = next;
      uLongf have = cap;
      int status = uncompress(out, &have, z, (uLong)z_len);
      if (status == Z_OK) { int rc = write_frame(out, (size_t)have); free(out); free(in); return rc == 0 ? 0 : 6; }
      if (status == Z_BUF_ERROR && cap < (uLongf)1 << 30) { cap *= 2; continue; }
      fprintf(stderr, "zlib-helper: uncompress failed (%d)\n", status);
      free(out); free(in); return 8;
    }
  }
  fprintf(stderr, "zlib-helper: unknown mode %s\n", argv[1]);
  free(in);
  return 2;
}
