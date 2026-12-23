# frozen_string_literal: true

require "fcntl"
require "json"
require "tempfile"
require_relative "oximg/version"
require_relative "oximg/binary"
require_relative "oximg/native"
require_relative "oximg/stripped"

# Ruby bindings for oximg (https://github.com/oximg/oximg):
# high-performance image compression and resizing, in-process work for a
# Ruby app without libvips or ImageMagick on the box.
#
#   Oximg.resize("in.jpg", "out.jpg", width: 750)
#   Oximg.resize("in.jpg", "out.webp", width: 750, height: 500, quality: 80)
#   Oximg.strip("upload.jpg", "clean.jpg")  # drop EXIF/GPS, XMP, IPTC; no re-encode
#   Oximg.probe("in.jpg")  #=> {content_type: "image/jpeg", format: :jpeg, ...}
#
# Rails/ActiveStorage integration, and URL building for a remote oximg
# server, live in the separate +oximg-rails+ gem.
module Oximg
  class Error < StandardError; end

  # No oximg executable could be found (or the configured one is not
  # executable). See Binary for the resolution order.
  class ExecutableNotFound < Error; end

  # The executable ran and refused: an unreadable source, an unsupported
  # format, a cap it was configured with. The message is the binary's
  # own stderr, which already names what it refused.
  class ProcessingError < Error
    # Exit status: 2 is a usage or configuration error, 1 a processing
    # failure.
    attr_reader :status

    def initialize(message, status = nil)
      super(message)
      @status = status
    end
  end

  # Output formats the CLI accepts for -f/--format.
  FORMATS = %i[jpg jpeg png webp avif].freeze

  # Encoder profiles: jpegli maximizes quality per byte (the default),
  # mozjpeg's fast/small trade differently.
  PRESETS = %i[jpegli fast small].freeze

  # What `resize` and `strip` may do with an embedded colour profile.
  ICC_MODES = %i[keep strip].freeze

  # Resize modes other than the default fit, spelled as the CLI's
  # --crop and --outside.
  MODES = %i[crop outside].freeze

  # The anchors +mode: :crop+ takes as +anchor:+, the part of the image
  # the crop keeps. Ruby spells them with "_"; the CLI's --crop=ANCHOR
  # and the route spell them with "-". Pinned to the binary's own table
  # (MODE_WORDS in src/main.rs) by a test there.
  ANCHORS = %i[top bottom left right top_left top_right bottom_left bottom_right].freeze

  # The OXIMG_* pipeline knobs an +env:+ may set for one call. Pinned to
  # the binary's own inventory (KNOBS in src/config.rs) by a test there,
  # so a knob the binary gains or drops cannot drift from this list.
  # Server-startup settings (OXIMG_KEY, OXIMG_BIND, ...) are not here:
  # a one-shot never reads them.
  KNOBS = %w[
    OXIMG_TIMING
    OXIMG_RESIZE
    OXIMG_RESIZE_BACKEND
    OXIMG_AUTO_ROTATE
    OXIMG_ICC
    OXIMG_DCT_MARGIN
    OXIMG_LINEAR_SHRINK
    OXIMG_JPEG_PROGRESSIVE
    OXIMG_JPEG_SEQUENTIAL_PIXELS
    OXIMG_JPEG_STREAMING_PIXELS
    OXIMG_FLATTEN_BG
    OXIMG_PNG_EFFORT
    OXIMG_PNG_QUANTIZE
    OXIMG_PNG_QUANTIZE_COLORS
    OXIMG_WEBP_QUALITY
    OXIMG_WEBP_EFFORT
    OXIMG_WEBP_DECODE_THREADS
    OXIMG_AVIF_QUALITY
    OXIMG_AVIF_ALPHA_QUALITY
    OXIMG_AVIF_SPEED
    OXIMG_AVIF_DECODE_THREADS
    OXIMG_MAX_SOURCE_BYTES
    OXIMG_MAX_SRC_PIXELS
    OXIMG_GIF_ANIMATION
    OXIMG_MAX_ANIM_FRAMES
    OXIMG_MAX_ANIM_WORK
    OXIMG_MAX_ANIM_DECODE_WORK
    OXIMG_ANIM_FRAME_STEP
    OXIMG_MAX_DECODED_BYTES
    OXIMG_LOG_DECODED_BYTES_ABOVE
    OXIMG_UPSTREAM_CONNECT_TIMEOUT
    OXIMG_UPSTREAM_TIMEOUT
    OXIMG_GCS_ENDPOINT
    OXIMG_S3_ENDPOINT
    OXIMG_S3_PATH_STYLE
    OXIMG_OVERLAP
  ].freeze

  CONTENT_TYPE_FORMATS = {
    "image/jpeg" => :jpeg,
    "image/png" => :png,
    "image/webp" => :webp,
    "image/avif" => :avif,
    "image/gif" => :gif
  }.freeze

  # The line `oximg probe` prints (src/cli.rs):
  #
  #   in.gif: image/gif 120x90 (10800 stored pixels), 3 frames, 1500ms, looping forever
  #   in.jpg: image/jpeg 3000x2000 (6000000 stored pixels), orientation 6 (displayed 2000x3000)
  #
  # The three fields the gem reports are pinned exactly, and so is the
  # orientation, which a non-upright source prints first after the
  # comma (its absence means 1; the displayed size is derived here from
  # it, not read). Everything after
  # the comma — the animation summary, printed for an animated source
  # only — is not read from this line (probe's <tt>animation: true</tt>
  # asks the CLI for JSON instead), and is deliberately
  # left unparsed rather than matched: a pattern that stopped at
  # `pixels)` is what broke probe when the CLI added that summary, and a
  # pattern that spelled the summary out would break again on the next
  # field. What is refused is output that is not exactly that one line:
  # a field missing, a continuation without the comma, or anything
  # printed before or after it. stderr is captured separately, so a
  # warning never lands here.
  PROBE_LINE = /\A[^\n]*: (\S+) (\d+)x(\d+) \(\d+ stored pixels\)(?:, orientation ([1-8]) \(displayed \d+x\d+\))?(?:,[^\n]*)?\n?\z/

  # The hash probe returns, built in one place for both of its paths
  # (the in-process library and the spawned executable).
  module Header # :nodoc:
    def self.build(content_type, width, height, orientation)
      # Orientations 5-8 exchange the axes on display.
      swapped = orientation >= 5
      {
        content_type: content_type,
        format: CONTENT_TYPE_FORMATS[content_type],
        width: width,
        height: height,
        orientation: orientation,
        display_width: swapped ? height : width,
        display_height: swapped ? width : height
      }
    end

    # The hash for <tt>animation: true</tt>, from the object
    # <tt>oximg probe --json</tt> prints (src/cli.rs).
    def self.from_json(json)
      summary = json.fetch("animation")&.then do |a|
        {frames: a.fetch("frames"), duration_ms: a.fetch("duration_ms"),
         loop_count: a.fetch("loop_count"), decode_work: a.fetch("decode_work")}
      end
      build(json.fetch("content_type"), json.fetch("width"), json.fetch("height"), json.fetch("orientation"))
        # complete: nil, not a guess, from an executable that predates
        # the field (0.22): this path runs whatever oximg is on PATH.
        .merge(animation: summary, complete: json.fetch("complete", nil))
    end
  end

  class << self
    # Absolute path to the executable in use; raises
    # ExecutableNotFound if there is none.
    def executable
      Binary.path
    end

    # Pins the executable, overriding discovery and OXIMG_BIN.
    def executable=(path)
      Binary.reset!
      Binary.path = path
    end

    # True when an executable can be found — for a boot-time check, or
    # for code that falls back to another processor.
    def available?
      Binary.available?
    end

    # Version of the executable, which is not necessarily this gem's
    # VERSION when the binary comes from PATH.
    def version
      Binary.version
    end

    # Fits +source+ within +width+ x +height+ and writes the re-encoded
    # image to +destination+. The source is never enlarged, and a zero
    # axis is unconstrained — <tt>width: 750</tt> alone is width-only,
    # and the default 0 x 0 re-encodes at the source's own size, which
    # is how you ask for compression without a resize.
    #
    # The output format follows +format:+, else +destination+'s
    # extension, else the source's own format. Returns the destination
    # path.
    #
    # +mode:+ asks for another shape. :crop covers the box and crops
    # the centre to the box's shape; :outside covers the box and keeps
    # the whole image, up to 8192 px on the longer side. Neither
    # enlarges, and both need +width+ and +height+. With :crop,
    # +anchor:+ keeps another part instead of the centre, one of
    # ANCHORS (:top, :top_left, ...).
    #
    # +icc:+ (:keep or :strip) and +auto_rotate:+ (true or false)
    # override the binary's OXIMG_ICC and OXIMG_AUTO_ROTATE for this
    # call only; nil leaves them to the environment (default: keep the
    # profile, apply the EXIF orientation).
    #
    # +env:+ sets any other pipeline knob for this call only, e.g.
    # <tt>env: {"OXIMG_JPEG_PROGRESSIVE" => "0"}</tt>: it reaches the
    # one child process this call spawns, never ENV, so it is safe in a
    # threaded job runner. Names must be in KNOBS; nil unsets a name
    # for the call. The binary validates the values, fail-closed.
    def resize(source, destination, width: 0, height: 0, quality: nil, format: nil, preset: nil,
      icc: nil, auto_rotate: nil, mode: nil, anchor: nil, env: nil)
      output = expand(destination, "destination")
      argv = resize_argv(source, output,
        width: width, height: height, quality: quality, format: format, preset: preset,
        icc: icc, auto_rotate: auto_rotate, mode: mode, anchor: anchor)
      Binary.run(*argv, env: knob_env(env))
      output
    end

    # Removes metadata — EXIF (GPS, camera, timestamps), XMP, IPTC,
    # comments — from a JPEG, PNG or WebP without re-encoding, and
    # writes the result to +destination+. Decoded pixels are identical;
    # a rotated photo keeps only its EXIF orientation, so it still
    # displays upright. +icc:+ is :keep or :strip (default: the
    # binary's OXIMG_ICC, else keep); dropping a CMYK JPEG's profile is
    # refused with a ProcessingError.
    #
    # Returns an Oximg::Stripped: the binary's own account of the run
    # (orientation kept, rotated?, not_rotated with a stable code). It
    # stands in for the destination path this returned before:
    # #to_path, #to_str and == against a String are the path.
    #
    # This is what <tt>saver(strip: true)</tt> / <tt>-strip</tt> did
    # under libvips or ImageMagick, minus the re-encode.
    #
    # <tt>auto_rotate: true</tt> turns a rotated JPEG upright instead,
    # still without re-encoding: the compressed 8x8 blocks are moved
    # (what <tt>jpegtran -perfect</tt> does), so its stored and displayed
    # dimensions agree for every reader and no orientation tag is left.
    # That is only exact when the edges it moves are whole 8 or 16 px
    # blocks; otherwise, and for PNG and WebP, the orientation is kept
    # as without it, and the result says why:
    #
    #   result = Oximg.strip(upload, clean, auto_rotate: true)
    #   unless result.upright?
    #     result.not_rotated.code  #=> :unaligned_edges, :corrupt, :over_limit, :not_jpeg
    #   end
    #
    # +env:+ is per-call knobs, as for resize.
    def strip(source, destination, icc: nil, auto_rotate: nil, env: nil)
      output = expand(destination, "destination")
      argv = strip_argv(source, output, icc: icc, auto_rotate: auto_rotate)
      child_env = knob_env(env)
      unless Binary.legacy_strip?
        begin
          out, = Binary.run(*argv, "--json", env: child_env)
          return Stripped.from_json(output, JSON.parse(out))
        rescue ProcessingError => e
          # An oximg older than 0.20 refuses the flag at parse time,
          # before it reads or writes anything: remember that, and run
          # the strip it does know.
          raise unless e.status == 2 && e.message.include?('unknown option "--json"')

          Binary.legacy_strip = true
        end
      end
      _, err = Binary.run(*argv, env: child_env)
      legacy_stripped(output, err)
    end

    # The child environment an +env:+ turns into: String names and
    # values, each name a known knob. A typo raises here rather than
    # being passed along and ignored, which is the same fail-closed
    # promise the binary makes about the values. Public for the same
    # reason as resize_argv.
    def knob_env(env)
      return {} if env.nil?
      raise ArgumentError, "env must be a Hash, got #{env.inspect}" unless env.is_a?(Hash)

      env.each_with_object({}) do |(name, value), out|
        key = name.to_s
        unless KNOBS.include?(key)
          raise ArgumentError, "unknown knob #{name.inspect} in env (one of Oximg::KNOBS)"
        end
        unless value.nil? || value.is_a?(String) || value.is_a?(Integer)
          raise ArgumentError, "#{key} must be a String, an Integer or nil, got #{value.inspect}"
        end

        out[key] = value&.to_s
      end
    end

    # The argv `strip` would run, minus the executable and the --json it
    # adds to read the outcome; public for the same reason as
    # resize_argv.
    def strip_argv(source, destination, icc: nil, auto_rotate: nil)
      argv = ["strip", expand(source, "source"), expand(destination, "destination")]
      argv.push("--icc", token(icc, ICC_MODES, "icc")) unless icc.nil?
      # Off is strip's own default, so false adds nothing.
      argv.push("--auto-rotate") if !auto_rotate.nil? && boolean(auto_rotate, "auto_rotate")
      argv
    end

    # Header-only inspection — no pixels are decoded. Returns
    # <tt>{content_type:, format:, width:, height:, orientation:,
    # display_width:, display_height:}</tt>. +width+ and +height+ are the
    # stored ones; +orientation+ is the EXIF value, 1..8 (1 when there is
    # none: the rule resize's auto-rotate applies and strip keeps), and
    # the display size is what a viewer honoring it shows, with the axes
    # exchanged for 5..8.
    #
    # +source+ is a path — a String, a Pathname, or anything with #path
    # such as a Tempfile — an open File, or a stream read from its
    # current position through #read(n): a StringIO, a pipe, a socket.
    # A String is always a path, so bytes already in memory go in as
    # <tt>StringIO.new(bytes)</tt>. An open File on a regular file is
    # read from its start, its position untouched, and it is the file
    # it holds that is read, whatever its name leads to by now. A closed
    # or write-only File, which cannot be read through, is read by its
    # name.
    #
    # With the probe library this runs in-process and reads only as much
    # of the source as the header takes (see in_process_probe?). Without it,
    # it spawns <tt>oximg probe</tt>, which reads the whole source, and an
    # IO is copied to a tempfile first. The answer is the same.
    #
    # <tt>animation: true</tt> adds +animation:+ to the hash: nil for a
    # source that is not animated (a still, a one-frame GIF), else
    # <tt>{frames:, duration_ms:, loop_count:, decode_work:}</tt> — what
    # the server's animation budgets are spent against, so a caller can
    # tell before building a URL whether a GIF will come back animated
    # or as its first frame. +frames+ is compared with
    # OXIMG_MAX_ANIM_FRAMES and +decode_work+ with
    # OXIMG_MAX_ANIM_DECODE_WORK (the sum, over every frame, of the
    # larger of the canvas and the frame's own rectangle; nil for an
    # animated WebP, which that budget does not price). +duration_ms+
    # and +loop_count+ (0: forever) are what oximg would emit. The
    # encode budget, OXIMG_MAX_ANIM_WORK, depends on the output size:
    # frames encoded x output width x output height, where the frames
    # encoded are +frames+ divided by the server's OXIMG_ANIM_FRAME_STEP
    # (1 unless set), rounded up.
    #
    # It also adds +complete:+, whether the source arrived whole: false
    # for a GIF that ends before its trailer or a WebP shorter than its
    # RIFF header declares — animated or not, because a GIF cut inside
    # its first frame has no summary and otherwise reads as a healthy
    # still, which the server then refuses — and true when it is whole.
    # nil for JPEG, PNG and AVIF, which are not checked, and when the
    # probe was spawned on an oximg executable of 0.22, which does not
    # report it. Whole means structurally whole: no pixel is decoded. A
    # truncated animation's +frames+ are the ones that arrived, and it is
    # priced by them.
    #
    # It is opt-in because of its cost: counting frames walks the whole
    # source, so all of it is read (and held in memory for the call)
    # where the header alone takes a prefix, and a stream is read to its
    # end. No pixel is decoded. Without the probe library it needs an
    # oximg executable of 0.22 or later.
    def probe(source, animation: false)
      boolean(animation, "animation")
      return probe_open_file(source, animation) if open_regular_file?(source)

      if stream?(source)
        return Native.probe_io(source, animation: animation) if Native.available?

        return probe_spawned_io(source, animation)
      end

      path = expand(source, "source")
      return Native.probe_path(path, animation: animation) if Native.available?

      probe_spawned(path, animation)
    end

    # True when probe runs in-process, through the probe library (see
    # Native); false when it spawns the executable. Either way
    # probe answers the same, and only its cost differs — this is for a
    # boot-time log, or a test that must know which path it took.
    def in_process_probe?
      Native.available?
    end

    # The argv `resize` would run, minus the executable. Public because
    # it is the honest way to see what a call turns into — and the way
    # to test that without a binary present.
    def resize_argv(source, destination, width: 0, height: 0, quality: nil, format: nil, preset: nil,
      icc: nil, auto_rotate: nil, mode: nil, anchor: nil)
      argv = [
        "resize",
        expand(source, "source"),
        dimension(width, "width").to_s,
        dimension(height, "height").to_s,
        expand(destination, "destination")
      ]
      argv.push("-q", bounded(quality, "quality", 1, 100).to_s) unless quality.nil?
      argv.push("-f", token(format, FORMATS, "format")) unless format.nil?
      argv.push("--preset", token(preset, PRESETS, "preset")) unless preset.nil?
      argv.push("--icc", token(icc, ICC_MODES, "icc")) unless icc.nil?
      argv.push(boolean(auto_rotate, "auto_rotate") ? "--auto-rotate" : "--no-auto-rotate") unless auto_rotate.nil?
      unless mode.nil?
        name = token(mode, MODES, "mode")
        # A mode is a shape, and a zero axis leaves none: the CLI refuses
        # it, and saying so here names the Ruby argument.
        if width.zero? || height.zero?
          raise ArgumentError, "mode: :#{name} needs both width and height"
        end
        flag = "--#{name}"
        unless anchor.nil?
          raise ArgumentError, "anchor: needs mode: :crop, not :#{name}" unless name == "crop"

          flag = "--crop=#{anchor_word(anchor)}"
        end
        argv.push(flag)
      end
      raise ArgumentError, "anchor: needs mode: :crop" if mode.nil? && !anchor.nil?

      argv
    end

    private

    def open_regular_file?(source)
      source.is_a?(File) && !source.closed? && source.stat.file?
    end

    # An open File is read through its descriptor, not by the name it
    # was opened under: the name may lead to another file by now
    # (replaced, renamed, or relative to a working directory the
    # process has since left). Positioned reads leave its position
    # alone. A write-only File cannot be read that way, and is read by
    # its name.
    def probe_open_file(file, animation)
      readable = (file.fcntl(Fcntl::F_GETFL) & Fcntl::O_ACCMODE) != Fcntl::O_WRONLY
      return Native.probe_file(file, animation: animation) if readable && Native.available?

      # A File made from a descriptor (File.for_fd) has no name.
      name = file.path.to_s.empty? ? nil : File.expand_path(file.path)
      if name && (!readable || File.identical?(file, name))
        return Native.probe_path(name, animation: animation) if Native.available?

        return probe_spawned(name, animation)
      end
      raise IOError, "a write-only File with no name cannot be probed" unless readable

      # The executable reads names only, and this one has moved on: it
      # gets a copy, made with positioned reads.
      Tempfile.create("oximg-probe") do |copy|
        copy.binmode
        offset = 0
        loop do
          chunk = file.pread(1 << 20, offset)
          copy.write(chunk)
          offset += chunk.bytesize
        rescue EOFError
          break
        end
        copy.flush
        probe_spawned(copy.path, animation)
      end
    end

    # The executable's answer for the file at +path+: its line, or with
    # +animation+ its JSON. An oximg older than 0.22 has no
    # <tt>probe --json</tt> and refuses the extra argument with its
    # usage, before reading anything. Its line has no decode work, so
    # there is nothing to fall back to: say what is missing.
    def probe_spawned(path, animation)
      unless animation
        out, = Binary.run("probe", path)
        return parse_probe(out)
      end

      begin
        out, = Binary.run("probe", path, "--json")
      rescue ProcessingError => e
        raise unless e.status == 2 && e.message.include?("usage: oximg probe <file> (try --help)")

        raise ProcessingError.new(
          "probe(animation: true) needs oximg 0.22 or later; #{Binary.path} is #{Binary.version}", 2
        )
      end
      Header.from_json(JSON.parse(out))
    end

    # Whether probe reads +source+ through #read rather than opening it
    # by name. Every IO answers #path since Ruby 3.2 — nil for a pipe,
    # "" for a socket, "<STDIN>" for STDIN — so for an IO that proves
    # nothing: an IO is a stream, except a closed File, which has
    # nothing left to read but its name (an open one on a regular file
    # never gets here). Anything else keeps the duck typing: #to_path
    # or #path (a Pathname, a Tempfile, an upload) is a path.
    def stream?(source)
      case source
      when String then false
      when File then !source.closed?
      when IO then true
      else !source.respond_to?(:to_path) && !source.respond_to?(:path) && source.respond_to?(:read)
      end
    end

    # The executable reads paths only, so without the library an IO
    # goes through a tempfile. It is read through #read(n) alone, as the
    # library reads it, so probe takes the same IO either way
    # (IO.copy_stream would also pass #read a buffer).
    def probe_spawned_io(io, animation)
      Tempfile.create("oximg-probe") do |file|
        file.binmode
        while (chunk = io.read(1 << 20)) && !chunk.empty?
          file.write(chunk)
        end
        file.flush
        probe_spawned(file.path, animation)
      end
    end

    # The hash `probe` builds from the line the CLI printed. Separate
    # from `probe` so the parser can be tested against every line the
    # CLI can print — the still form, each loop spelling — without a
    # binary present; private because nothing outside needs it.
    def parse_probe(output)
      match = output.match(PROBE_LINE)
      raise ProcessingError, "unparsable probe output: #{output.inspect}" unless match

      Header.build(match[1], Integer(match[2]), Integer(match[3]), match[4] ? Integer(match[4]) : 1)
    end

    # The summary every oximg since 0.18 ends a strip with, after
    # "oximg: wrote <out> " (src/cli.rs). Those releases are frozen, so
    # their wording is a fixed format here, though it is not a contract
    # for later ones (they have --json). Removed block names are JPEG
    # segment names or 4-byte chunk types, so the tail is unambiguous.
    LEGACY_STRIP_SUMMARY = /\A\((\d+) bytes, ([^;\s]+); (.*?)(?:; kept orientation ([2-8])(?:, not rotated: (.*))?|; rotated orientation ([2-8]) upright)?\)\z/m

    # The result from an oximg without --json, read from that summary
    # rather than by probing: probe stops looking for the orientation
    # after 1 MiB of metadata and needs a header libjpeg reads, where
    # strip does neither. The reason a rotation was not made has no
    # code before 0.20, so it is :unknown, with the binary's sentence.
    def legacy_stripped(output, stderr)
      prefix = "oximg: wrote #{output} "
      line = stderr.lines.map(&:chomp).reverse.find { |l| l.start_with?(prefix) }
      match = line && line.delete_prefix(prefix).match(LEGACY_STRIP_SUMMARY)
      raise ProcessingError, "unparsable strip summary: #{stderr.strip.inspect}" unless match

      kept = match[4] && Integer(match[4])
      why = match[5] && Stripped::NotRotated.new(code: :unknown, message: match[5])
      Stripped.new(path: output, bytes: Integer(match[1]), content_type: match[2],
        orientation: kept, rotated: match[6] && Integer(match[6]), not_rotated: why)
    end

    # Absolute paths throughout: a relative name beginning with "-"
    # would otherwise reach the CLI's argument parser as a flag, and
    # the caller rarely controls what an uploaded file is called.
    def expand(path, name)
      if path.respond_to?(:path)
        path = path.path
      elsif path.respond_to?(:to_path)
        path = path.to_path
      end
      path = path.to_s
      raise ArgumentError, "#{name} path is empty" if path.strip.empty?

      File.expand_path(path)
    end

    # No upper bound: the server's 8192 cap guards request shapes, and
    # is not a limit of the pipeline the CLI drives.
    def dimension(value, name)
      unless value.is_a?(Integer) && value >= 0
        raise ArgumentError, "#{name} must be a non-negative Integer, got #{value.inspect}"
      end

      value
    end

    def bounded(value, name, min, max)
      unless value.is_a?(Integer) && value >= min && value <= max
        raise ArgumentError, "#{name} must be an Integer in #{min}..#{max}, got #{value.inspect}"
      end

      value
    end

    # Strictly true or false: a truthy "0" or "false" read as true would
    # rotate exactly the images the caller asked not to.
    def boolean(value, name)
      unless value == true || value == false
        raise ArgumentError, "#{name} must be true or false, got #{value.inspect}"
      end

      value
    end

    def token(value, allowed, name)
      token = value.to_s.downcase
      unless allowed.include?(token.to_sym)
        raise ArgumentError, "unknown #{name} #{value.inspect} (#{allowed.join("|")})"
      end

      token
    end

    # :top_left (or "top-left") to the CLI's "top-left".
    def anchor_word(anchor)
      token(anchor.to_s.tr("-", "_"), ANCHORS, "anchor").tr("_", "-")
    end
  end
end
