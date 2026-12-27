#!/bin/sh
# Regenerates the HLS fixtures with ffmpeg (run as a black box).
# usage: make.sh <output dir>
set -e
OUT=${1:?output dir}
mkdir -p "$OUT" && cd "$OUT"
FF="ffmpeg -hide_banner -loglevel error -y -fflags +bitexact"
SRC_V="-f lavfi -i testsrc2=size=64x48:rate=5:duration=4"
SRC_A="-f lavfi -i sine=frequency=440:sample_rate=22050:duration=4"
ENC_V="-c:v libx264 -preset veryslow -profile:v baseline -pix_fmt yuv420p -g 5 -keyint_min 5 -sc_threshold 0 -bf 0 -flags:v +bitexact"
ENC_A="-c:a aac -b:a 16k -ac 1 -flags:a +bitexact"

# 1. fMP4 ladder: two video variants and a separate audio rendition.
mkdir -p fmp4 && (cd fmp4 && $FF $SRC_V $SRC_A \
  -filter_complex "[0:v]split=2[v0][v1s];[v1s]scale=96:72[v1]" \
  -map "[v0]" -map "[v1]" -map 1:a $ENC_V -crf:v:0 40 -crf:v:1 34 $ENC_A \
  -f hls -hls_time 1 -hls_playlist_type vod -hls_segment_type fmp4 \
  -hls_fmp4_init_filename "init_%v.mp4" -hls_segment_filename "%v_%d.m4s" \
  -master_pl_name master.m3u8 \
  -var_stream_map "v:0,agroup:aud,name:low v:1,agroup:aud,name:high a:0,agroup:aud,language:en,name:audio" \
  "%v.m3u8")

# 1b. The lower video rendition again, counting time in 1/90000 s
#     instead of 1/10240 s (a variant change across time scales).
mkdir -p fmp4_90k && (cd fmp4_90k && $FF $SRC_V -map 0:v $ENC_V -crf 40 \
  -f hls -hls_time 1 -hls_playlist_type vod -hls_segment_type fmp4 \
  -hls_segment_options video_track_timescale=90000 \
  -hls_fmp4_init_filename "init.mp4" -hls_segment_filename "v_%d.m4s" media.m3u8)

# 2. MPEG-TS: one variant, audio and video in the same segments.
mkdir -p ts && (cd ts && $FF $SRC_V $SRC_A -map 0:v -map 1:a $ENC_V -crf 40 $ENC_A \
  -f hls -hls_time 1 -hls_playlist_type vod -hls_segment_type mpegts \
  -hls_segment_filename "s%d.ts" media.m3u8)

# 3. The same content and segmentation under AES-128 with a key file
#    (each e<N>.ts decrypts to s<N>.ts of the previous set).
mkdir -p aes && (cd aes && printf '\000\021\042\063\104\125\146\167\210\231\252\273\314\335\356\377' > key.bin && \
  printf 'key.bin\nkey.bin\n' > keyinfo && \
  $FF $SRC_V $SRC_A -map 0:v -map 1:a $ENC_V -crf 40 $ENC_A \
  -f hls -hls_time 1 -hls_playlist_type vod -hls_segment_type mpegts \
  -hls_key_info_file keyinfo -hls_segment_filename "e%d.ts" media.m3u8 && rm keyinfo)

# 4. Byte-range single-file form, fMP4 and MPEG-TS.
mkdir -p range_fmp4 && (cd range_fmp4 && $FF $SRC_V $SRC_A -map 0:v -map 1:a $ENC_V -crf 40 $ENC_A \
  -f hls -hls_time 1 -hls_playlist_type vod -hls_segment_type fmp4 -hls_flags single_file media.m3u8)
#    The transport stream written this way is ts/s0.ts .. s3.ts end to
#    end, so only its playlist is kept.
mkdir -p range_ts && (cd range_ts && $FF $SRC_V $SRC_A -map 0:v -map 1:a $ENC_V -crf 40 $ENC_A \
  -f hls -hls_time 1 -hls_playlist_type vod -hls_segment_type mpegts -hls_flags single_file media.m3u8 && \
  cat ../ts/s0.ts ../ts/s1.ts ../ts/s2.ts ../ts/s3.ts | cmp - media.ts && rm media.ts)

# Check: every encrypted segment decrypts (openssl, as a second black
# box) to its clear twin.
for n in 0 1 2 3; do
  openssl aes-128-cbc -d -K 00112233445566778899aabbccddeeff -iv 00000000000000000000000000000000 \
    -in aes/e$n.ts | cmp - ts/s$n.ts
done
