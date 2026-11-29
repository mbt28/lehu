/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (C) 2026 Mehmet Tekbas */
/*
 * The video engine's JPEG decoder (cedrus with its JPEG patches) as three
 * calls: open a session for pictures of one size, decode one, close.
 *
 * A memory-to-memory device, single-planar: the whole file is queued on
 * OUTPUT (no media request: the kernel parses the headers itself), the
 * picture comes back on CAPTURE as NV12, in 32 x 32 tiles (ST12) on the
 * engines that write it so (the F1C200s), in plain rows on the others (the
 * F133): whichever the driver has. One buffer each way, one picture at a
 * time. Baseline 8-bit only, 4:2:0 on the F1C200s: anything the engine
 * will not take comes back with the error flag, and the caller decodes it
 * itself.
 *
 * A picture in plain rows has its CAPTURE buffer asked for as cached
 * memory (V4L2_MEMORY_FLAG_NON_COHERENT): where the kernel grants it, the
 * picture is read from the mapping as fast as from any memory. Where it
 * does not, and for a picture in tiles always (the F1C200s, as before),
 * the mapping is uncached and the caller copies the picture out whole
 * before reading it.
 *
 * Written in C so the kernel's own header lays out the structures (struct
 * v4l2_buffer holds a timeval, whose size the ioctl numbers encode).
 * Every call returns 0 on success and -errno on failure, after retrying
 * EINTR.
 */
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#include <linux/videodev2.h>

#ifndef V4L2_PIX_FMT_NV12_32L32
#define V4L2_PIX_FMT_NV12_32L32 v4l2_fourcc('S', 'T', '1', '2')
#endif
#ifndef V4L2_MEMORY_FLAG_NON_COHERENT
#define V4L2_MEMORY_FLAG_NON_COHERENT (1 << 0)
#endif

/* How long a picture may take: a tile takes about a millisecond. */
#define DECODE_TIMEOUT_MS 500

struct lehu_jpeg {
	int fd;
	void *in;
	size_t in_len;
	void *out;
	size_t out_len;
	uint32_t width, height, luma_pitch, luma_size;
	/* The picture's rows are plain (NV12), not in tiles (ST12): `luma_pitch`
	 * bytes apart, the chroma's from byte `luma_size`. */
	int linear;
	/* The CAPTURE mapping is cached memory. */
	int cached;
	/* The picture's bytes in the CAPTURE buffer. */
	size_t picture;
};

static int xioctl(int fd, unsigned long req, void *arg)
{
	int r;
	do
		r = ioctl(fd, req, arg);
	while (r < 0 && errno == EINTR);
	return r < 0 ? -errno : 0;
}

/* The device takes JPEG on its OUTPUT queue. */
static int takes_jpeg(int fd)
{
	struct v4l2_fmtdesc d;
	for (uint32_t i = 0; i < 64; i++) {
		memset(&d, 0, sizeof(d));
		d.index = i;
		d.type = V4L2_BUF_TYPE_VIDEO_OUTPUT;
		if (xioctl(fd, VIDIOC_ENUM_FMT, &d) < 0)
			return 0;
		if (d.pixelformat == V4L2_PIX_FMT_JPEG)
			return 1;
	}
	return 0;
}

/* A single-planar memory-to-memory device that takes JPEG: its descriptor,
 * else -ENODEV. */
static int open_device(const char *path)
{
	int fd = open(path, O_RDWR | O_NONBLOCK | O_CLOEXEC);
	if (fd < 0)
		return -errno;
	struct v4l2_capability cap;
	memset(&cap, 0, sizeof(cap));
	if (xioctl(fd, VIDIOC_QUERYCAP, &cap) < 0) {
		close(fd);
		return -ENODEV;
	}
	uint32_t caps = (cap.capabilities & V4L2_CAP_DEVICE_CAPS) ? cap.device_caps : cap.capabilities;
	if (!(caps & V4L2_CAP_VIDEO_M2M) || !(caps & V4L2_CAP_STREAMING) || !takes_jpeg(fd)) {
		close(fd);
		return -ENODEV;
	}
	return fd;
}

/* The CAPTURE queue has the format `fourcc`, for the OUTPUT format set. */
static int has_format(int fd, uint32_t fourcc)
{
	struct v4l2_fmtdesc d;
	for (uint32_t i = 0; i < 64; i++) {
		memset(&d, 0, sizeof(d));
		d.index = i;
		d.type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
		if (xioctl(fd, VIDIOC_ENUM_FMT, &d) < 0)
			return 0;
		if (d.pixelformat == fourcc)
			return 1;
	}
	return 0;
}

static int set_formats(struct lehu_jpeg *j, uint32_t max_input)
{
	struct v4l2_format f;
	memset(&f, 0, sizeof(f));
	f.type = V4L2_BUF_TYPE_VIDEO_OUTPUT;
	f.fmt.pix.pixelformat = V4L2_PIX_FMT_JPEG;
	f.fmt.pix.width = j->width;
	f.fmt.pix.height = j->height;
	f.fmt.pix.sizeimage = max_input;
	int r = xioctl(j->fd, VIDIOC_S_FMT, &f);
	if (r < 0)
		return r;
	/* An engine that has plain rows as well as tiles (the F133) is asked
	 * for the rows: they come in cached memory and are read where they
	 * lie. One that has only tiles (the F1C200s) gives tiles. */
	int rows = has_format(j->fd, V4L2_PIX_FMT_NV12);
	memset(&f, 0, sizeof(f));
	f.type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
	f.fmt.pix.pixelformat = V4L2_PIX_FMT_NV12_32L32;
	f.fmt.pix.width = j->width;
	f.fmt.pix.height = j->height;
	r = rows ? -1 : xioctl(j->fd, VIDIOC_S_FMT, &f);
	if (r == 0 && f.fmt.pix.pixelformat == V4L2_PIX_FMT_NV12_32L32) {
		if (f.fmt.pix.width != j->width || f.fmt.pix.height != j->height)
			return -EINVAL;
		/* Tiles of 32 x 32: the luma's whole tiles, then the chroma's. */
		j->luma_pitch = (j->width + 31) & ~31u;
		j->luma_size = j->luma_pitch * ((j->height + 31) & ~31u);
		j->picture = (size_t)j->luma_size + j->luma_size / 2;
		return 0;
	}
	/* No tiles on this engine: what it has instead, which must be NV12 in
	 * plain rows. Its rows may be longer than the picture's and there may
	 * be more of them (both rounded up to 16); the chroma follows them.
	 * Asked for by name first, should the driver have more than one; what
	 * it then says it has is what counts. */
	memset(&f, 0, sizeof(f));
	f.type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
	f.fmt.pix.pixelformat = V4L2_PIX_FMT_NV12;
	f.fmt.pix.width = j->width;
	f.fmt.pix.height = j->height;
	xioctl(j->fd, VIDIOC_S_FMT, &f);
	memset(&f, 0, sizeof(f));
	f.type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
	r = xioctl(j->fd, VIDIOC_G_FMT, &f);
	if (r < 0)
		return r;
	if (f.fmt.pix.pixelformat != V4L2_PIX_FMT_NV12 || f.fmt.pix.width < j->width ||
	    f.fmt.pix.height < j->height || f.fmt.pix.bytesperline < f.fmt.pix.width ||
	    f.fmt.pix.bytesperline > 16384 || f.fmt.pix.height > 16384)
		return -EINVAL;
	j->linear = 1;
	j->luma_pitch = f.fmt.pix.bytesperline;
	j->luma_size = j->luma_pitch * f.fmt.pix.height;
	j->picture = (size_t)j->luma_size + (size_t)j->luma_pitch * ((j->height + 1) / 2);
	return 0;
}

/* One MMAP buffer on queue `type`, mapped. With `cached`, asked for as
 * cached memory, and `*cached` says whether the kernel granted it (it
 * echoes the flag); a kernel that refuses the request outright is asked
 * again without. */
static int map_buffer(int fd, uint32_t type, void **ptr, size_t *len, int *cached)
{
	struct v4l2_requestbuffers rb;
	memset(&rb, 0, sizeof(rb));
	rb.count = 1;
	rb.type = type;
	rb.memory = V4L2_MEMORY_MMAP;
	if (cached)
		rb.flags = V4L2_MEMORY_FLAG_NON_COHERENT;
	int r = xioctl(fd, VIDIOC_REQBUFS, &rb);
	if (r < 0 && cached) {
		memset(&rb, 0, sizeof(rb));
		rb.count = 1;
		rb.type = type;
		rb.memory = V4L2_MEMORY_MMAP;
		r = xioctl(fd, VIDIOC_REQBUFS, &rb);
	}
	if (r < 0)
		return r;
	if (rb.count < 1)
		return -ENOMEM;
	if (cached)
		*cached = (rb.flags & V4L2_MEMORY_FLAG_NON_COHERENT) != 0;
	struct v4l2_buffer b;
	memset(&b, 0, sizeof(b));
	b.type = type;
	b.memory = V4L2_MEMORY_MMAP;
	b.index = 0;
	r = xioctl(fd, VIDIOC_QUERYBUF, &b);
	if (r < 0)
		return r;
	void *p = mmap(NULL, b.length, PROT_READ | PROT_WRITE, MAP_SHARED, fd, b.m.offset);
	if (p == MAP_FAILED)
		return -errno;
	*ptr = p;
	*len = b.length;
	return 0;
}

void lehu_jpeg_close(struct lehu_jpeg *j)
{
	if (!j)
		return;
	if (j->fd >= 0) {
		int t = V4L2_BUF_TYPE_VIDEO_OUTPUT;
		xioctl(j->fd, VIDIOC_STREAMOFF, &t);
		t = V4L2_BUF_TYPE_VIDEO_CAPTURE;
		xioctl(j->fd, VIDIOC_STREAMOFF, &t);
	}
	if (j->in)
		munmap(j->in, j->in_len);
	if (j->out)
		munmap(j->out, j->out_len);
	if (j->fd >= 0)
		close(j->fd);
	free(j);
}

/*
 * A session for `width` x `height` pictures of up to `max_input` bytes, on
 * the first /dev/videoN that decodes JPEG. Its device's path goes to
 * `path` (`path_len` bytes). NULL with -errno in `*err` when there is
 * none (-ENODEV) or it would not start.
 */
struct lehu_jpeg *lehu_jpeg_open(uint32_t width, uint32_t height, uint32_t max_input, char *path,
				 size_t path_len, int *err)
{
	*err = -ENODEV;
	if (path_len)
		path[0] = 0;
	int fd = -ENODEV;
	char name[32];
	for (int i = 0; i < 16 && fd < 0; i++) {
		snprintf(name, sizeof(name), "/dev/video%d", i);
		fd = open_device(name);
	}
	if (fd < 0)
		return NULL;
	if (path_len)
		snprintf(path, path_len, "%s", name);
	struct lehu_jpeg *j = calloc(1, sizeof(*j));
	if (!j) {
		close(fd);
		*err = -ENOMEM;
		return NULL;
	}
	j->fd = fd;
	j->width = width;
	j->height = height;
	int r = set_formats(j, max_input);
	if (r == 0)
		r = map_buffer(fd, V4L2_BUF_TYPE_VIDEO_OUTPUT, &j->in, &j->in_len, NULL);
	if (r == 0)
		r = map_buffer(fd, V4L2_BUF_TYPE_VIDEO_CAPTURE, &j->out, &j->out_len,
			       j->linear ? &j->cached : NULL);
	if (r == 0 && j->out_len < j->picture)
		r = -EINVAL;
	int t = V4L2_BUF_TYPE_VIDEO_OUTPUT;
	if (r == 0)
		r = xioctl(fd, VIDIOC_STREAMON, &t);
	t = V4L2_BUF_TYPE_VIDEO_CAPTURE;
	if (r == 0)
		r = xioctl(fd, VIDIOC_STREAMON, &t);
	if (r < 0) {
		lehu_jpeg_close(j);
		*err = r;
		return NULL;
	}
	*err = 0;
	return j;
}

/* Bytes of luma at the start of a picture (32-tiled, or its rows with
 * whatever the engine rounds them up to); the chroma follows. */
uint32_t lehu_jpeg_luma_size(const struct lehu_jpeg *j)
{
	return j->luma_size;
}

/* How the picture lies in its buffer: `*linear` 1 for plain rows
 * `*pitch` bytes apart (0: 32 x 32 tiles), `*cached` 1 when the mapping is
 * cached memory, which may be read where it is. */
void lehu_jpeg_layout(const struct lehu_jpeg *j, int *linear, uint32_t *pitch, int *cached)
{
	*linear = j->linear;
	*pitch = j->luma_pitch;
	*cached = j->cached;
}

static int dequeue(int fd, uint32_t type, uint32_t *flags)
{
	struct v4l2_buffer b;
	memset(&b, 0, sizeof(b));
	b.type = type;
	b.memory = V4L2_MEMORY_MMAP;
	int r = xioctl(fd, VIDIOC_DQBUF, &b);
	if (r == 0)
		*flags |= b.flags;
	return r;
}

/*
 * Decode the `len` bytes at `data`. On success `*out` points at the
 * picture (`*out_len` bytes, laid out as `lehu_jpeg_layout` says, valid
 * until the next call); unless the mapping is cached, copy it out whole
 * before reading it. -EBADMSG when the engine would not decode this file
 * (a progressive one, one in a sampling it does not take, or a corrupt
 * one): decode it some other way.
 */
int lehu_jpeg_decode(struct lehu_jpeg *j, const uint8_t *data, size_t len, const uint8_t **out,
		     size_t *out_len)
{
	if (len == 0 || len > j->in_len)
		return -EFBIG;
	memcpy(j->in, data, len);
	struct v4l2_buffer b;
	memset(&b, 0, sizeof(b));
	b.type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
	b.memory = V4L2_MEMORY_MMAP;
	b.index = 0;
	int r = xioctl(j->fd, VIDIOC_QBUF, &b);
	if (r < 0)
		return r;
	memset(&b, 0, sizeof(b));
	b.type = V4L2_BUF_TYPE_VIDEO_OUTPUT;
	b.memory = V4L2_MEMORY_MMAP;
	b.index = 0;
	b.bytesused = (uint32_t)len;
	r = xioctl(j->fd, VIDIOC_QBUF, &b);
	if (r < 0) {
		/* Take the capture buffer back so the next call can queue it. */
		int t = V4L2_BUF_TYPE_VIDEO_CAPTURE;
		xioctl(j->fd, VIDIOC_STREAMOFF, &t);
		xioctl(j->fd, VIDIOC_STREAMON, &t);
		return r;
	}
	uint32_t flags = 0;
	int got_in = 0, got_out = 0;
	while (!got_in || !got_out) {
		struct pollfd p = { .fd = j->fd, .events = POLLIN | POLLOUT };
		int n = poll(&p, 1, DECODE_TIMEOUT_MS);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0 || (p.revents & POLLERR)) {
			/* Stuck: both queues back to empty, for the next call. */
			int t = V4L2_BUF_TYPE_VIDEO_OUTPUT;
			xioctl(j->fd, VIDIOC_STREAMOFF, &t);
			xioctl(j->fd, VIDIOC_STREAMON, &t);
			t = V4L2_BUF_TYPE_VIDEO_CAPTURE;
			xioctl(j->fd, VIDIOC_STREAMOFF, &t);
			xioctl(j->fd, VIDIOC_STREAMON, &t);
			return n < 0 ? -errno : -ETIMEDOUT;
		}
		if (!got_in && (p.revents & POLLOUT) &&
		    dequeue(j->fd, V4L2_BUF_TYPE_VIDEO_OUTPUT, &flags) == 0)
			got_in = 1;
		if (!got_out && (p.revents & POLLIN) &&
		    dequeue(j->fd, V4L2_BUF_TYPE_VIDEO_CAPTURE, &flags) == 0)
			got_out = 1;
	}
	if (flags & V4L2_BUF_FLAG_ERROR)
		return -EBADMSG;
	*out = j->out;
	*out_len = j->picture;
	return 0;
}
