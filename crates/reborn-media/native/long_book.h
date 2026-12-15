/* SPDX-License-Identifier: MIT
 * Local and HTTP range-backed, non-fragmented AAC books. Let MOV read tags, chapters, artwork and
 * codec setup with a small prefix of the audio track. Read the real samples
 * directly from their source. Only the AVIO header view changes, never the file.
 * Included by media.c after RbCancel. */
typedef struct { int64_t pos, end; } BookBox;
typedef struct { uint32_t sample, delta; int64_t time; } BookTime;
typedef struct { uint32_t sample, chunk, count; } BookChunk;
typedef struct { int64_t pos; uint32_t value; } BookPatch;
enum { BOOK_PAGE = 4096, BOOK_RUNS = 16384 };

typedef int (*BookReadAt)(void *source, int64_t pos, uint8_t *dst, int size);
typedef struct {
  int fd;
  BookReadAt read_at;
  void *source;
  RbCancel *cancel;
  int64_t length, offsets, sizes, duration, delay;
  uint32_t samples, width, fixed, times, chunks;
  BookTime *time;
  BookChunk *chunk;
  BookPatch patch[6];
  uint32_t page, index, run, next_chunk;
  int64_t offset, pts, cursor;
  uint8_t data[BOOK_PAGE * 4];
} Book;

static void book_free(Book *b) {
  if (!b) return;
  free(b->time);
  free(b->chunk);
  free(b);
}

static int book_get(Book *b, int64_t pos, void *dst, size_t n) {
  return pos >= 0 && pos <= b->length - (int64_t)n && !interrupted(b->cancel) &&
         (b->read_at ? b->read_at(b->source, pos, dst, (int)n)
                     : pread(b->fd, dst, n, pos) == (ssize_t)n);
}

/* Walk siblings only, with a fixed nesting depth at the call sites. */
static BookBox book_find(Book *b, BookBox parent, const char *type) {
  uint8_t h[16];
  int64_t pos = parent.pos;
  for (int i = 0; i < 256 && parent.end - pos >= 8; i++) {
    if (!book_get(b, pos, h, 8)) break;
    uint64_t size = AV_RB32(h);
    int header = 8;
    if (size == 1) {
      if (parent.end - pos < 16 || !book_get(b, pos + 8, h + 8, 8)) break;
      size = AV_RB64(h + 8);
      header = 16;
    }
    if (size < (unsigned)header || size > (uint64_t)(parent.end - pos)) break;
    if (!memcmp(h + 4, type, 4)) return (BookBox){pos + header, pos + (int64_t)size};
    pos += (int64_t)size;
  }
  return (BookBox){0};
}

static int book_head(Book *b, BookBox box, uint8_t *data, int n) {
  return box.end - box.pos >= n && book_get(b, box.pos, data, n);
}

static int book_edits(Book *b, BookBox track) {
  BookBox edits = book_find(b, track, "edts");
  if (!edits.pos) return 1;
  BookBox list = book_find(b, edits, "elst");
  uint8_t h[28];
  if (!book_head(b, list, h, 20) || AV_RB32(h + 4) != 1) return 0;
  if (h[0] == 1) {
    if (!book_head(b, list, h, 28) || AV_RB64(h + 16) > INT32_MAX) return 0;
    b->delay = AV_RB64(h + 16);
    return AV_RB32(h + 24) == 65536;
  }
  b->delay = AV_RB32(h + 12);
  return !h[0] && b->delay <= INT32_MAX && AV_RB32(h + 16) == 65536;
}

static int book_runs(Book *b, BookBox sc, BookBox ts, uint32_t count) {
  /* Batch run reads on the SD card. Reuse the size cache before playback. */
  for (uint32_t i = 0; i < b->chunks; i++) {
    if (i % 1024 == 0 && !book_get(b, sc.pos + 8 + i * 12, b->data,
                                  12 * FFMIN(1024, b->chunks - i))) return 0;
    const uint8_t *h = b->data + 12 * (i % 1024);
    if (AV_RB32(h + 8) != 1) return 0;
    BookChunk *c = &b->chunk[i];
    c->chunk = AV_RB32(h) - 1;
    c->count = AV_RB32(h + 4);
    if (!c->count || c->chunk >= count || (!i && c->chunk)) return 0;
  }
  b->chunk[b->chunks].chunk = count;
  uint64_t total = 0;
  for (uint32_t i = 0; i < b->chunks; i++) {
    BookChunk *c = &b->chunk[i];
    if (c[1].chunk <= c->chunk) return 0;
    total += (uint64_t)c->count * (c[1].chunk - c->chunk);
    if (total > b->samples) return 0;
    c[1].sample = total;
  }
  if (total != b->samples) return 0;
  for (uint32_t i = 0; i < b->times; i++) {
    if (i % 1024 == 0 && !book_get(b, ts.pos + 8 + i * 8, b->data,
                                  8 * FFMIN(1024, b->times - i))) return 0;
    const uint8_t *h = b->data + 8 * (i % 1024);
    BookTime *t = &b->time[i];
    uint32_t n = AV_RB32(h);
    t->delta = AV_RB32(h + 4);
    if (!n || n > b->samples - t->sample || !t->delta || t->delta > 65536) return 0;
    t[1].sample = t->sample + n;
    t[1].time = t->time + (int64_t)n * t->delta;
  }
  b->duration = b->time[b->times].time - b->delay;
  if (b->time[b->times].sample != b->samples || b->duration <= 0) return 0;

  return 1;
}

static int book_tables(Book *b, BookBox table) {
  BookBox sizes = book_find(b, table, "stsz");
  uint8_t h[16];
  if (!book_head(b, sizes, h, 12)) return 0;
  b->samples = AV_RB32(h + 8);
  b->fixed = AV_RB32(h + 4);
  b->sizes = sizes.pos + 12;
  if (b->samples < (b->read_at ? 65536 : 1000000) || b->samples > INT32_MAX ||
      (!b->fixed && b->samples > (sizes.end - b->sizes) / 4)) return 0;
  BookBox desc = book_find(b, table, "stsd");
  if (!book_head(b, desc, h, 16) || AV_RB32(h + 4) != 1 ||
      memcmp(h + 12, "mp4a", 4) || book_find(b, table, "ctts").pos) return 0;

  BookBox offsets = book_find(b, table, "stco");
  b->width = offsets.pos ? 4 : 8;
  if (!offsets.pos) offsets = book_find(b, table, "co64");
  if (!book_head(b, offsets, h, 8)) return 0;
  uint32_t count = AV_RB32(h + 4);
  b->offsets = offsets.pos + 8;
  if (!count || count > b->samples || count > (offsets.end - b->offsets) / b->width) return 0;

  BookBox sc = book_find(b, table, "stsc");
  BookBox ts = book_find(b, table, "stts");
  if (!book_head(b, sc, h, 8)) return 0;
  b->chunks = AV_RB32(h + 4);
  if (!book_head(b, ts, h, 8)) return 0;
  b->times = AV_RB32(h + 4);
  if (!b->chunks || !b->times || b->chunks > BOOK_RUNS || b->times > BOOK_RUNS ||
      b->chunks > (sc.end - sc.pos - 8) / 12 || b->times > (ts.end - ts.pos - 8) / 8)
    return 0;
  b->chunk = calloc(b->chunks + 1, sizeof(BookChunk));
  b->time = calloc(b->times + 1, sizeof(BookTime));
  if (!b->chunk || !b->time) return 0;
  if (!book_runs(b, sc, ts, count)) return 0;
  /* Keep all box boundaries and media offsets intact. MOV skips unused
   * table tails via AVIO seek, including multi-megabyte stsz payloads. */
  uint32_t prefix = FFMIN(64, FFMIN(b->chunk[0].count, b->time[1].sample));
  b->patch[0] = (BookPatch){sizes.pos + 8, prefix};
  b->patch[1] = (BookPatch){offsets.pos + 4, 1};
  b->patch[2] = (BookPatch){sc.pos + 4, 1};
  b->patch[3] = (BookPatch){sc.pos + 12, prefix};
  b->patch[4] = (BookPatch){ts.pos + 4, 1};
  b->patch[5] = (BookPatch){ts.pos + 8, prefix};
  b->page = UINT32_MAX;
  b->cursor = -1;
  return 1;
}

static Book *book_open(int fd, int64_t length, RbCancel *cancel,
                       BookReadAt read_at, void *source) {
  uint8_t h[12];
  if (length < 1000000) return NULL;
  Book *b = calloc(1, sizeof(*b));
  if (!b) return NULL;
  b->fd = fd;
  b->length = length;
  b->cancel = cancel;
  b->read_at = read_at;
  b->source = source;
  if (!book_get(b, 0, h, 8) || memcmp(h + 4, "ftyp", 4)) goto fail;
  BookBox movie = book_find(b, (BookBox){0, length}, "moov");
  BookBox audio = {0}, track = {0};
  if (!movie.pos || book_find(b, movie, "mvex").pos) goto fail;
  for (int i = 0; i < 32; i++) {
    BookBox tr = book_find(b, movie, "trak");
    if (!tr.pos) {
      if (audio.pos && book_edits(b, track) && book_tables(b, audio)) return b;
      break;
    }
    movie.pos = tr.end;
    BookBox media = book_find(b, tr, "mdia");
    if (!book_head(b, book_find(b, media, "hdlr"), h, 12)) break;
    if (memcmp(h + 8, "soun", 4)) continue;
    if (audio.pos) break;
    track = tr;
    audio = book_find(b, book_find(b, media, "minf"), "stbl");
    if (!audio.pos) break;
  }
fail:
  book_free(b);
  return NULL;
}

static void book_header(Book *b, int64_t pos, uint8_t *buf, size_t n) {
  for (unsigned i = 0; i < FF_ARRAY_ELEMS(b->patch); i++) {
    BookPatch p = b->patch[i];
    int64_t offset = p.pos - pos;
    if (offset <= -4 || offset >= (int64_t)n) continue;
    for (int j = 0; j < 4; j++)
      if (offset + j >= 0 && offset + j < (int64_t)n)
        buf[offset + j] = p.value >> (24 - 8 * j);
  }
}

static uint32_t book_size(Book *b, uint32_t index) {
  if (b->fixed) return b->fixed;
  uint32_t page = index / BOOK_PAGE * BOOK_PAGE;
  if (page != b->page) {
    b->page = UINT32_MAX;
    if (!book_get(b, b->sizes + 4LL * page, b->data,
                  4 * FFMIN(BOOK_PAGE, b->samples - page))) return 0;
    b->page = page;
  }
  return AV_RB32(b->data + (index - page) * 4);
}

/* stsc maps a sample to its containing chunk. Only sum variable sizes
 * inside that chunk, never across the preceding chunks of the book. */
static int book_locate(Book *b, uint32_t index) {
  BookChunk *c = b->chunk;
  while (c[1].sample <= index) c++;
  uint32_t within = (index - c->sample) % c->count;
  uint32_t chunk = c->chunk + (index - c->sample) / c->count;
  uint8_t raw[8];
  if (!book_get(b, b->offsets + (int64_t)b->width * chunk, raw, b->width)) return AVERROR(EIO);
  uint64_t offset = b->width == 4 ? AV_RB32(raw) : AV_RB64(raw);
  if (offset >= (uint64_t)b->length) return AVERROR_INVALIDDATA;
  for (uint32_t i = index - within; i < index; i++) {
    uint32_t size = book_size(b, i);
    if (!size || size > 65536 || size > (uint64_t)b->length - offset) return AVERROR_INVALIDDATA;
    offset += size;
  }
  b->offset = offset;
  b->next_chunk = index - within + c->count;
  return 0;
}

static int book_seek(Book *b, int64_t ms, AVRational base) {
  int64_t target = av_rescale_q(ms, (AVRational){1, 1000}, base);
  if (target < 0 || target >= b->duration) return AVERROR(EINVAL);
  target += b->delay;
  uint32_t run = 0;
  while (b->time[run + 1].time <= target) run++;
  BookTime t = b->time[run];
  uint32_t index = t.sample + (target - t.time) / t.delta;
  /* Decode overlap before the target. The normal PCM seek trim drops it. */
  index = index > 2 ? index - 2 : 0;
  while (b->time[run].sample > index) run--;
  t = b->time[run];
  int r = book_locate(b, index);
  if (r < 0) return r;
  b->index = index;
  b->run = run;
  b->pts = t.time + (int64_t)(index - t.sample) * t.delta;
  return 0;
}

static int book_packet(Book *b, FILE *file, AVPacket *packet, int stream) {
  if (b->index >= b->samples) return AVERROR_EOF;
  if (b->index == b->next_chunk) {
    int r = book_locate(b, b->index);
    if (r < 0) return r;
  }
  uint32_t size = book_size(b, b->index);
  if (!size || size > 65536 || size > b->length - b->offset) return AVERROR_INVALIDDATA;
  if (file && b->cursor != b->offset) {
    b->cursor = -1;
    if (fseeko(file, b->offset, SEEK_SET)) return AVERROR(EIO);
  }
  int r = av_new_packet(packet, size);
  if (r < 0) return r;
  if (file ? fread(packet->data, 1, size, file) != size
           : !book_get(b, b->offset, packet->data, size)) {
    b->cursor = -1;
    av_packet_unref(packet);
    return AVERROR(EIO);
  }
  if (b->index == b->time[b->run + 1].sample) b->run++;
  packet->stream_index = stream;
  packet->pos = b->offset;
  packet->pts = packet->dts = b->pts - b->delay;
  packet->duration = b->time[b->run].delta;
  b->pts += packet->duration;
  b->offset += size;
  b->cursor = b->offset;
  b->index++;
  return 0;
}
