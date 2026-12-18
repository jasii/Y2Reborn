// Five seconds of 16 kHz mono S16_LE on stdin. Private pipe to the parent.
// Start the engine before reading so capture and initialization can overlap.
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <time.h>
#include "sherpa-onnx/c-api/c-api.h"

enum { rate = 16000, count = rate * 5, block = rate / 50 };
static int16_t pcm[count];
static float samples[count];

static long long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return 1000LL * t.tv_sec + t.tv_nsec / 1000000;
}

// Keep 240 ms on either side of speech. In continuous noise the full
// recording is preferable to guessing where the words start.
static int trim(int *start, int *end) {
    int energy[count / block], peak = 0;
    for (int i = 0; i < count / block; ++i) {
        int total = 0, mean = 0;
        for (int j = i * block; j < (i + 1) * block; ++j) mean += pcm[j];
        mean /= block;
        for (int j = i * block; j < (i + 1) * block; ++j)
            total += pcm[j] < mean ? mean - pcm[j] : pcm[j] - mean;
        energy[i] = total / block;
        if (energy[i] > peak) peak = energy[i];
    }
    // Estimate the quiet floor from the lowest tenth of the windows.
    int floor = 0;
    for (int bit = 16384; bit; bit >>= 1) {
        int below = 0;
        for (int i = 0; i < count / block; ++i)
            if (energy[i] <= floor + bit) ++below;
        if (below < count / block / 10) floor += bit;
    }
    int threshold = peak / 32;
    int adaptive = floor * 3;
    if (adaptive > peak / 4) adaptive = peak / 4;
    if (threshold < adaptive) threshold = adaptive;
    if (threshold < 120) threshold = 120;
    int first = -1, last = 0;
    for (int i = 1; i < count / block; ++i) {
        if (energy[i] < threshold || energy[i - 1] < threshold) continue;
        if (first < 0) first = i - 1;
        last = i + 1;
    }
    if (first < 0) return 0;
    *start = first > 12 ? (first - 12) * block : 0;
    *end = last + 12 < count / block ? (last + 12) * block : count;
    return 1;
}

static long long decode(const SherpaOnnxOfflineRecognizer *engine, int start, int end, char text[512]) {
    long long begin = now_ms();
    const SherpaOnnxOfflineStream *stream = SherpaOnnxCreateOfflineStream(engine);
    if (!stream) return -1;
    SherpaOnnxAcceptWaveformOffline(stream, rate, samples + start, end - start);
    SherpaOnnxDecodeOfflineStream(engine, stream);
    const SherpaOnnxOfflineRecognizerResult *result = SherpaOnnxGetOfflineStreamResult(stream);
    int ok = result && result->text && strlen(result->text) < 512;
    if (ok) {
        strcpy(text, result->text);
        for (char *p = text; *p; ++p)
            if (*p == '\n' || *p == '\r') *p = ' ';
    }
    if (result) SherpaOnnxDestroyOfflineRecognizerResult(result);
    SherpaOnnxDestroyOfflineStream(stream);
    return ok ? now_ms() - begin : -1;
}

static int recognize(const SherpaOnnxOfflineRecognizer *engine, int serve,
                     int bench, long long load) {
    for (int i = 0; i < count; ++i) samples[i] = pcm[i] / 32768.f;
    int start = 0, end = 0;
    char text[512] = "", repeat[512] = "", full[512] = "";
    long long first = 0, warm = 0, baseline = 0;
    if (trim(&start, &end)) {
        first = decode(engine, start, end, text);
        if (bench) {
            warm = decode(engine, start, end, repeat);
            baseline = decode(engine, 0, count, full);
        }
    }
    struct rusage usage;
    if (first < 0 || warm < 0 || baseline < 0 || getrusage(RUSAGE_SELF, &usage)) return 4;
    if (serve) {
        puts(text);
        return fflush(stdout) ? 5 : 0;
    }
    printf("%ld %lld %d %lld %lld %lld\n%s\n%s\n%s\n", usage.ru_maxrss,
           load, (end - start) / 16, first, warm, baseline, text, repeat, full);
    return 0;
}

int main(int argc, char **argv) {
    struct rlimit no_core = {0, 0};
    if (setrlimit(RLIMIT_CORE, &no_core) || argc != 2) return 1;
    int serve = !strcmp(argv[1], "serve");
#if Y2_MIC_DIAGNOSTIC
    if (!serve && strcmp(argv[1], "quick") && strcmp(argv[1], "2") && strcmp(argv[1], "4"))
        return 1;
#else
    if (!serve) return 1;
#endif
    int bench = !serve && strcmp(argv[1], "quick") != 0;
    int threads = !strcmp(argv[1], "2") ? 2 : 4;
    long long begin = now_ms();
    SherpaOnnxOfflineRecognizerConfig config = {0};
    config.feat_config.sample_rate = rate;
    config.feat_config.feature_dim = 80;
    config.model_config.moonshine.encoder = "encoder_model.ort";
    config.model_config.moonshine.merged_decoder = "decoder_model_merged.ort";
    config.model_config.tokens = "tokens.txt";
    config.model_config.num_threads = threads;
    config.model_config.model_type = "moonshine";
    config.model_config.provider = serve ? "cpu:cpu.conf" : "cpu";
    config.decoding_method = "greedy_search";
    const SherpaOnnxOfflineRecognizer *engine = SherpaOnnxCreateOfflineRecognizer(&config);
    if (!engine) return 2;
    long long load = now_ms() - begin;
    do {
        size_t n = fread(pcm, sizeof(*pcm), count, stdin);
        if (!n && serve && feof(stdin)) break;
        if (n != count) return 3;
        int rc = recognize(engine, serve, bench, load);
        explicit_bzero(pcm, sizeof(pcm));
        explicit_bzero(samples, sizeof(samples));
        if (rc) return rc;
    } while (serve);
    SherpaOnnxDestroyOfflineRecognizer(engine);
    return 0;
}
