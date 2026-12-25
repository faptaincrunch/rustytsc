/* What scripts/check-patches.sh runs against FreeRDP with and without this fork's patches: it
 * decodes the same made-up RemoteFX Progressive pictures (MS-RDPEGFX 2.2.4.2) with whichever
 * libfreerdp3 it is loaded with, and prints
 *   picture WxH HASH          a hash of every pixel after every update,
 *   update TILES CPU MEDIAN   processor time and median time of an update, in microseconds,
 *   page CPU MEDIAN           the same for a whole screen of a mostly white page, little of it new,
 *   memory KB                 what the decoder holds after small updates at 2560x1440.
 * With an argument it only decodes a few pictures, on one processor core, for the build that
 * counts what runs (tune() in crates/freerdp-sys/build.rs).
 * FreeRDP's own encoder makes the pictures. It sends each at once and without Windows'
 * "extrapolated" transform, so layer() rewrites its stream: a coarse first picture and two
 * refinements (their data made up: what matters is that every build decodes the same). */
#define _GNU_SOURCE
#include <freerdp/codec/color.h>
#include <freerdp/codec/progressive.h>
#include <freerdp/codec/region.h>
#include <malloc.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <time.h>
#include <unistd.h>

#define FORMAT PIXEL_FORMAT_BGRX32

enum
{
	BLOCK_CONTEXT = 0xCCC3,
	BLOCK_REGION = 0xCCC4,
	BLOCK_TILE_FIRST = 0xCCC6,
	BLOCK_TILE_UPGRADE = 0xCCC7
};

static UINT64 state = 88172645463325252ull;

static UINT64 rnd(void)
{
	state ^= state << 13;
	state ^= state >> 7;
	state ^= state << 17;
	return state;
}

static UINT32 get(const BYTE* p, int bytes)
{
	UINT32 v = 0;
	for (int i = bytes - 1; i >= 0; i--)
		v = v << 8 | p[i];
	return v;
}

static BYTE* put(BYTE* p, UINT32 v, int bytes)
{
	for (int i = 0; i < bytes; i++)
		*p++ = (BYTE)(v >> (8 * i));
	return p;
}

static BYTE* put_bytes(BYTE* p, const BYTE* from, size_t n)
{
	memcpy(p, from, n);
	return p + n;
}

/* Whether most of the picture is empty: refinements are then a few bytes each. */
static BOOL page;

/* A refinement of tile `head` (its 7 bytes of quantizers, place and flags). */
static BYTE* put_upgrade(BYTE* o, const BYTE* head, BYTE quality)
{
	BYTE* start = o;
	UINT32 len[6];
	o = put(o, BLOCK_TILE_UPGRADE, 2) + 4;
	o = put_bytes(o, head, 7);
	*o++ = quality;
	for (int k = 0; k < 6; k++) /* for Y, Cb and Cr: run-length data, then raw bits */
	{
		if (page)
			len[k] = (k & 1) ? 16 : 4 + (UINT32)(rnd() % 24);
		else
			len[k] = (k & 1) ? 1200 : 300 + (UINT32)(rnd() % 200);
		o = put(o, len[k], 2);
	}
	for (int k = 0; k < 6; k++)
		for (UINT32 i = 0; i < len[k]; i++)
			*o++ = (BYTE)((k & 1) ? rnd() >> 33 : rnd() & (rnd() >> 7) & (rnd() >> 14));
	put(start + 2, (UINT32)(o - start), 4);
	return o;
}

/* Pass 0 to 2 of the picture in the encoder's stream `in`, written to `out`: its length. */
static UINT32 layer(const BYTE* in, UINT32 n, BYTE* out, int pass)
{
	static const BYTE quality[3] = { 0, 1, 0xFF };
	BYTE* o = out;
	for (UINT32 at = 0; at + 6 <= n;)
	{
		const BYTE* b = in + at;
		const UINT32 type = get(b, 2), len = get(b + 2, 4);
		at += len;
		if (type != BLOCK_REGION)
		{
			o = put_bytes(o, b, len);
			if (type == BLOCK_CONTEXT)
				o[9 - (int)len] |= 1; /* refinements may follow */
			continue;
		}
		const UINT32 rects = get(b + 7, 2), quants = b[9], levels = b[10], tiles = get(b + 12, 2);
		BYTE* region = o;
		o = put_bytes(o, b, 18 + 8 * rects + 5 * quants);
		region[10] = 2;  /* two quality levels below the full one */
		region[11] |= 1; /* the extrapolated transform */
		for (int level = 0; level < 2; level++)
		{
			*o++ = level ? 50 : 25;
			memset(o, level ? 0x11 : 0x33, 15);
			o += 15;
		}
		const BYTE* first = o;
		const BYTE* tile = b + 18 + 8 * rects + 5 * quants + 16 * levels;
		for (UINT32 i = 0; i < tiles; i++)
		{
			const UINT32 size = get(tile + 2, 4);
			if (pass > 0)
				o = put_upgrade(o, tile + 6, quality[pass]);
			else
			{
				o = put(put(o, BLOCK_TILE_FIRST, 2), size + 1, 4);
				o = put_bytes(o, tile + 6, 8);
				*o++ = quality[0];
				o = put_bytes(o, tile + 14, size - 14);
			}
			tile += size;
		}
		put(region + 14, (UINT32)(o - first), 4);
		put(region + 2, (UINT32)(o - region), 4);
	}
	return (UINT32)(o - out);
}

/* Something like text on a page, different in every frame. */
static void draw(BYTE* px, UINT32 w, UINT32 h, UINT32 frame)
{
	for (UINT32 y = 0; y < h; y++)
		for (UINT32 x = 0; x < w; x++)
		{
			const BOOL ink = (!page || y / 64 % 4 == 1) && (x * 7 + y * 13 + frame * 31) / 9 % 11 < 4 && y / 3 % 5;
			memset(px + 4 * ((size_t)y * w + x), ink ? 20 : 245, 4);
		}
}

static double now_us(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (double)t.tv_sec * 1e6 + (double)t.tv_nsec / 1e3;
}

static double cpu_us(void)
{
	struct rusage u;
	getrusage(RUSAGE_SELF, &u);
	return (double)(u.ru_utime.tv_sec + u.ru_stime.tv_sec) * 1e6 +
	       (double)(u.ru_utime.tv_usec + u.ru_stime.tv_usec);
}

static long resident_kb(void)
{
	long all = 0, resident = 0;
	FILE* f = fopen("/proc/self/statm", "r");
	if (!f || fscanf(f, "%ld %ld", &all, &resident) != 2)
		exit(2);
	fclose(f);
	return resident * (sysconf(_SC_PAGESIZE) / 1024);
}

static int by_value(const void* a, const void* b)
{
	const double x = *(const double*)a, y = *(const double*)b;
	return (x > y) - (x < y);
}

typedef struct
{
	UINT32 w, h, bytes, frame, id;
	PROGRESSIVE_CONTEXT *encoder, *decoder;
	BYTE *source, *shown, *stream;
	UINT64 hash;
	double cpu, took[1024];
	UINT32 updates;
} Desktop;

static void* need(void* p)
{
	if (!p)
	{
		fputs("out of memory\n", stderr);
		exit(2);
	}
	return p;
}

/* One frame of the top left `w` x `h`, in its three passes. `pause`: let the decoder's threads
 * go to sleep between updates, as they do in a session. */
static void frame(Desktop* d, UINT32 w, UINT32 h, BOOL pause)
{
	const RECTANGLE_16 r = { 0, 0, (UINT16)w, (UINT16)h };
	REGION16 region;
	BYTE* encoded = NULL;
	UINT32 size = 0;
	region16_init(&region);
	draw(d->source, d->w, h, d->frame++);
	if (!region16_union_rect(&region, &region, &r) ||
	    progressive_compress(d->encoder, d->source, d->bytes, FORMAT, d->w, d->h, 4 * d->w,
	                         &region, &encoded, &size) < 0)
	{
		fputs("the encoder failed\n", stderr);
		exit(2);
	}
	region16_uninit(&region);
	for (int pass = 0; pass < 3; pass++)
	{
		const UINT32 n = layer(encoded, size, d->stream, pass);
		REGION16 changed;
		region16_init(&changed);
		if (pause)
			usleep(1500);
		const double t = now_us(), c = cpu_us();
		if (progressive_decompress(d->decoder, d->stream, n, d->shown, FORMAT, 4 * d->w, 0, 0,
		                           &changed, 1, ++d->id) < 0)
		{
			fputs("the decoder refused an update\n", stderr);
			exit(2);
		}
		if (d->updates < 1024)
			d->took[d->updates++] = now_us() - t;
		if (pause)
			usleep(300); /* the threads' way back to sleep counts too */
		d->cpu += cpu_us() - c;
		region16_uninit(&changed);
		for (UINT32 i = 0; !pause && i < d->bytes; i += 4)
			d->hash = (d->hash ^ get(d->shown + i, 4)) * 1099511628211ull;
	}
}

static void open_desktop(Desktop* d, UINT32 w, UINT32 h)
{
	memset(d, 0, sizeof(*d));
	d->w = w;
	d->h = h;
	d->bytes = 4 * w * h;
	d->hash = 1469598103934665603ull;
	d->encoder = need(progressive_context_new(TRUE));
	d->decoder = need(progressive_context_new(FALSE));
	d->source = need(calloc(1, d->bytes));
	d->shown = need(calloc(1, d->bytes));
	d->stream = need(malloc(4096 + (size_t)(w / 64 + 1) * (h / 64 + 1) * 12288));
	if (progressive_create_surface_context(d->decoder, 1, w, h) < 0)
		exit(2);
}

static void close_desktop(Desktop* d)
{
	progressive_context_free(d->encoder);
	progressive_context_free(d->decoder);
	free(d->source);
	free(d->shown);
	free(d->stream);
}

static int train(void)
{
	Desktop d;
	cpu_set_t one;
	CPU_ZERO(&one);
	CPU_SET(sched_getcpu(), &one);
	/* The counters are shared: on many cores at once they take minutes. */
	if (sched_setaffinity(0, sizeof(one), &one) != 0)
		return 2;
	open_desktop(&d, 1280, 768);
	for (int n = 0; n < 8; n++)
	{
		page = n % 4 != 0; /* mostly as a desktop is */
		frame(&d, d.w, d.h, TRUE);
		for (int small = 0; small < 10; small++)
			frame(&d, 256, 64, TRUE);
	}
	close_desktop(&d);
	return 0;
}

int main(int argc, char** argv)
{
	(void)argv;
	if (argc > 1)
		return train();

	static const UINT32 sizes[][2] = { { 2560, 1440 }, { 1366, 768 }, { 1281, 721 },
		                               { 200, 130 },   { 65, 63 },    { 1, 1 } };
	static const UINT32 tiles[][2] = { { 1, 1 }, { 4, 1 }, { 8, 1 }, { 8, 4 }, { 40, 4 }, { 40, 22 } };
	Desktop d;

	for (size_t i = 0; i < sizeof(sizes) / sizeof(sizes[0]); i++)
	{
		open_desktop(&d, sizes[i][0], sizes[i][1]);
		for (int n = 0; n < 6; n++) /* whole pictures and parts of them */
			frame(&d, n % 2 ? (d.w + 1) / 2 : d.w, n % 3 ? (d.h + 1) / 2 : d.h, FALSE);
		page = TRUE;
		for (int n = 0; n < 3; n++)
			frame(&d, d.w, d.h, FALSE);
		page = FALSE;
		printf("picture %ux%u %016llx\n", d.w, d.h, (unsigned long long)d.hash);
		close_desktop(&d);
	}

	open_desktop(&d, 2560, 1440);
	for (size_t i = 0; i < sizeof(tiles) / sizeof(tiles[0]); i++)
	{
		const UINT32 count = tiles[i][0] * tiles[i][1];
		d.updates = 0;
		d.cpu = 0;
		for (int n = 0; n < (count > 100 ? 30 : 100); n++)
			frame(&d, 64 * tiles[i][0], 64 * tiles[i][1], TRUE);
		qsort(d.took, d.updates, sizeof(double), by_value);
		printf("update %u %.0f %.0f\n", count, d.cpu / d.updates, d.took[d.updates / 2]);
	}
	page = TRUE;
	d.updates = 0;
	d.cpu = 0;
	for (int n = 0; n < 30; n++)
		frame(&d, d.w, d.h, TRUE);
	qsort(d.took, d.updates, sizeof(double), by_value);
	printf("page %.0f %.0f\n", d.cpu / d.updates, d.took[d.updates / 2]);
	page = FALSE;
	/* Whole pictures were shown; then small updates, as at a desk. */
	for (int n = 0; n < 100; n++)
		frame(&d, 256, 64, TRUE);
	const long with = resident_kb();
	progressive_context_free(d.decoder);
	d.decoder = NULL;
	malloc_trim(0);
	printf("memory %ld\n", with - resident_kb());
	return 0;
}
