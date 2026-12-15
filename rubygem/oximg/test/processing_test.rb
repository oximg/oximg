# frozen_string_literal: true

require "test_helper"
require "pathname"
require "stringio"
require "zlib"

# End-to-end against a real binary: the argv tests pin what the gem
# says, these pin that the CLI still answers it. Skipped when no
# executable is around.
class Oximg::ProcessingTest < Oximg::Test
  def setup
    super
    require_executable!
  end

  def test_fits_within_the_box_without_enlarging
    in_tmpdir do |dir|
      out = File.join(dir, "out.jpg")
      assert_equal out, Oximg.resize(fixture("photo.jpg"), out, width: 100, height: 100)

      probed = Oximg.probe(out)
      assert_equal :jpeg, probed[:format]
      assert_operator probed[:width], :<=, 100
      assert_operator probed[:height], :<=, 100
    end
  end

  # photo.jpg is 200x150.
  def test_crop_and_outside_reach_the_binary
    in_tmpdir do |dir|
      out = File.join(dir, "out.jpg")
      Oximg.resize(fixture("photo.jpg"), out, width: 100, height: 100, mode: :crop)
      assert_equal [100, 100], Oximg.probe(out).values_at(:width, :height)
      Oximg.resize(fixture("photo.jpg"), out, width: 100, height: 100, mode: :outside)
      assert_equal [133, 100], Oximg.probe(out).values_at(:width, :height)
    end
  end

  # photo.jpg is wide, so a square crop moves only on x: :top_left keeps
  # the same pixels as :left, and both differ from the centre.
  def test_a_crop_anchor_reaches_the_binary
    in_tmpdir do |dir|
      crop = lambda do |anchor|
        out = File.join(dir, "#{anchor || "centre"}.png")
        Oximg.resize(fixture("photo.jpg"), out, width: 100, height: 100, mode: :crop, anchor: anchor)
        File.binread(out)
      end
      left = crop.call(:left)
      assert_equal left, crop.call(:top_left)
      refute_equal left, crop.call(nil)
      refute_equal left, crop.call(:right)
    end
  end

  def test_a_zero_axis_is_unconstrained
    in_tmpdir do |dir|
      out = File.join(dir, "out.jpg")
      Oximg.resize(fixture("photo.jpg"), out, width: 100)
      assert_equal 100, Oximg.probe(out)[:width]
    end
  end

  def test_transcodes_by_destination_extension
    in_tmpdir do |dir|
      out = File.join(dir, "out.webp")
      Oximg.resize(fixture("photo.jpg"), out, width: 100)
      assert_equal :webp, Oximg.probe(out)[:format]
    end
  end

  def test_an_explicit_format_beats_the_extension
    in_tmpdir do |dir|
      out = File.join(dir, "out.bin")
      Oximg.resize(fixture("photo.jpg"), out, width: 100, format: :png)
      assert_equal :png, Oximg.probe(out)[:format]
    end
  end

  # The compression-only call: no resize, just a re-encode.
  def test_re_encodes_at_the_sources_own_size_by_default
    in_tmpdir do |dir|
      source = Oximg.probe(fixture("photo.jpg"))
      out = File.join(dir, "out.jpg")
      Oximg.resize(fixture("photo.jpg"), out, quality: 60)

      probed = Oximg.probe(out)
      assert_equal [source[:width], source[:height]], [probed[:width], probed[:height]]
      assert_operator File.size(out), :<, File.size(fixture("photo.jpg"))
    end
  end

  # Issue #128, end to end: photo.jpg with an Exif orientation 6 and an
  # ICC profile spliced in after SOI. The defaults rotate (150x200) and
  # keep the profile; the overrides do neither, and beat the knobs.
  def test_icc_and_auto_rotate_override_the_environment
    in_tmpdir do |dir|
      source = File.join(dir, "rotated-icc.jpg")
      File.binwrite(source, tagged_photo)
      out = File.join(dir, "out.jpg")

      Oximg.resize(source, out)
      assert_equal [150, 200], Oximg.probe(out).values_at(:width, :height)
      assert_includes File.binread(out), "ICC_PROFILE"

      Oximg.resize(source, out, icc: :strip, auto_rotate: false)
      assert_equal [200, 150], Oximg.probe(out).values_at(:width, :height)
      refute_includes File.binread(out), "ICC_PROFILE"

      with_env("OXIMG_ICC", "0") do
        with_env("OXIMG_AUTO_ROTATE", "0") do
          Oximg.resize(source, out, icc: :keep, auto_rotate: true)
        end
      end
      assert_equal [150, 200], Oximg.probe(out).values_at(:width, :height)
      assert_includes File.binread(out), "ICC_PROFILE"
    end
  end

  # env: reaches the binary, and only for that call: four threads at
  # once, alternating OXIMG_ICC=0, each get their own answer.
  def test_env_applies_to_one_call_only
    in_tmpdir do |dir|
      source = File.join(dir, "rotated-icc.jpg")
      File.binwrite(source, tagged_photo)
      outs = 8.times.map { |i| File.join(dir, "out#{i}.jpg") }
      outs.each_slice(4).each do |batch|
        batch.each_with_index.map do |out, i|
          Thread.new { Oximg.resize(source, out, env: i.even? ? {"OXIMG_ICC" => "0"} : {}) }
        end.each(&:join)
      end
      outs.each_with_index do |out, i|
        assert_equal i.odd?, File.binread(out).include?("ICC_PROFILE"), "call #{i}"
      end
      assert_nil ENV["OXIMG_ICC"]
    end
  end

  # The binary validates knob values the same fail-closed way it does at
  # startup: a bad one is a usage error, exit 2.
  def test_env_values_are_validated_by_the_binary
    in_tmpdir do |dir|
      error = assert_raises(Oximg::ProcessingError) do
        Oximg.resize(fixture("photo.jpg"), File.join(dir, "out.jpg"), env: {"OXIMG_WEBP_QUALITY" => "lots"})
      end
      assert_equal 2, error.status
      assert_match(/OXIMG_WEBP_QUALITY/, error.message)
    end
  end

  def test_strip_takes_env
    in_tmpdir do |dir|
      source = File.join(dir, "rotated-icc.jpg")
      File.binwrite(source, tagged_photo)
      out = File.join(dir, "out.jpg")
      Oximg.strip(source, out, env: {"OXIMG_ICC" => "0"})
      refute_includes File.binread(out), "ICC_PROFILE"
    end
  end

  def test_probe_reads_headers_only
    probed = Oximg.probe(fixture("photo.jpg"))
    assert_equal "image/jpeg", probed[:content_type]
    assert_operator probed[:width], :>, 0
    assert_operator probed[:height], :>, 0
  end

  # The CLI appends ", 3 frames, 1500ms, looping forever" for an
  # animated source. This is the line as the binary really prints it;
  # the other loop spellings, which no fixture reaches, are in
  # ProbeTest.
  def test_probe_reads_an_animated_source
    probed = Oximg.probe(fixture("anim.gif"))
    assert_equal(upright("image/gif", :gif, 120, 90), probed)

    probed = Oximg.probe(fixture("animated.webp"))
    assert_equal(upright("image/webp", :webp, 64, 48), probed)
  end

  # animation: true adds the summary the server's animation budgets are
  # spent against (#187), from `oximg probe --json`: frames, and the
  # decode work of three full 120x90 frames. A WebP has no decode
  # budget, a still no animation; without the option the hash is as it
  # was.
  def test_probe_reports_the_animation_summary
    refute Oximg.in_process_probe?
    assert_equal(
      upright("image/gif", :gif, 120, 90)
        .merge(animation: {frames: 3, duration_ms: 1500, loop_count: 0, decode_work: 32_400}, complete: true),
      Oximg.probe(fixture("anim.gif"), animation: true)
    )
    assert_equal({frames: 2, duration_ms: 200, loop_count: 0, decode_work: nil},
      Oximg.probe(fixture("animated.webp"), animation: true)[:animation])
    {"still.gif" => true, "photo.jpg" => nil}.each do |name, complete|
      probed = Oximg.probe(fixture(name), animation: true)
      assert probed.key?(:animation), name
      assert_nil probed[:animation], name
      assert probed.key?(:complete), name
      complete.nil? ? assert_nil(probed[:complete], name) : assert_equal(complete, probed[:complete], name)
    end
    refute Oximg.probe(fixture("anim.gif")).key?(:animation)
    refute Oximg.probe(fixture("anim.gif")).key?(:complete)
    refute Oximg.probe(fixture("anim.gif"), animation: false).key?(:animation)
  end

  # A source cut short (#191) says complete: false, animated or not:
  # an animation keeps the frames that arrived, and a GIF cut inside
  # its first frame, or a still, has no summary to say it with.
  def test_probe_reports_a_truncated_source
    gif = File.binread(fixture("anim.gif"))
    still = File.binread(fixture("still.gif"))
    webp = File.binread(fixture("animated.webp"))
    photo = File.binread(fixture("photo.webp"))
    {
      gif.byteslice(0, gif.bytesize - 1) => {frames: 3, duration_ms: 1500, loop_count: 0, decode_work: 32_400},
      gif.byteslice(0, 318) => {frames: 2, duration_ms: 1000, loop_count: 0, decode_work: 21_600},
      # Cut inside the first frame, and a still: no summary, and
      # complete: false is the only sign.
      gif.byteslice(0, 120) => nil,
      still.byteslice(0, 600) => nil,
      webp.byteslice(0, 200) => {frames: 1, duration_ms: 100, loop_count: 0, decode_work: nil},
      photo.byteslice(0, photo.bytesize / 2) => nil
    }.each do |bytes, summary|
      probed = Oximg.probe(StringIO.new(bytes), animation: true)
      assert_equal [summary, false], probed.values_at(:animation, :complete), "#{bytes.bytesize} bytes"
    end
  end

  # An IO and an open File go through the same tempfile and name as
  # without the option.
  def test_probe_reports_the_animation_summary_of_an_io_and_a_file
    want = Oximg.probe(fixture("anim.gif"), animation: true)
    assert_equal want, Oximg.probe(StringIO.new(File.binread(fixture("anim.gif"))), animation: true)
    File.open(fixture("anim.gif"), "rb") do |file|
      assert_equal want, Oximg.probe(file, animation: true)
    end
  end

  # A frame rectangle larger than the logical screen is priced at its
  # own area: 4 + 9, not frames x width x height = 8.
  def test_probe_prices_a_frame_larger_than_the_screen
    probed = Oximg.probe(StringIO.new(oversized_frame_gif), animation: true)
    assert_equal [2, 2], probed.values_at(:width, :height)
    assert_equal [2, 13], probed[:animation].values_at(:frames, :decode_work)
  end

  # GIF is decode-only, but it is still a content type the CLI emits,
  # so probe has to name it.
  def test_probe_names_gif_as_a_format
    probed = Oximg.probe(fixture("still.gif"))
    assert_equal(upright("image/gif", :gif, 240, 180), probed)
  end

  # Nothing in the fixture to strip: the bytes come back unchanged.
  def test_strip_writes_the_source_without_its_metadata
    in_tmpdir do |dir|
      out = File.join(dir, "out.webp")
      assert_equal out, Oximg.strip(fixture("photo.webp"), out)
      assert_equal File.binread(fixture("photo.webp")), File.binread(out)
    end
  end

  # photo.jpg is 200x150 at 4:2:0: a transpose (5) moves no partial
  # block and comes out upright, while a quarter turn (6) would move
  # the 150-px edge, which is not whole 16-px blocks, so it keeps its tag.
  def test_strip_auto_rotate_turns_a_jpeg_upright_when_it_is_exact
    in_tmpdir do |dir|
      source = File.join(dir, "transposed.jpg")
      File.binwrite(source, tagged_photo(5))
      out = File.join(dir, "out.jpg")
      assert_equal out, Oximg.strip(source, out, auto_rotate: true)
      assert_equal [150, 200, 1], Oximg.probe(out).values_at(:width, :height, :orientation)
      refute_includes File.binread(out), "Exif"
      assert_includes File.binread(out), "ICC_PROFILE"

      File.binwrite(source, tagged_photo(6))
      Oximg.strip(source, out, auto_rotate: true)
      assert_equal [200, 150, 6], Oximg.probe(out).values_at(:width, :height, :orientation)
    end
  end

  # #176: the result is the binary's own account of the run, and a
  # stable code says why a rotated source was left tagged, one fixture
  # per code.
  def test_strip_reports_whether_it_rotated
    in_tmpdir do |dir|
      source = File.join(dir, "in.jpg")
      out = File.join(dir, "out.jpg")
      File.binwrite(source, tagged_photo(5))
      result = Oximg.strip(source, out, auto_rotate: true)
      assert_predicate result, :rotated?
      assert_predicate result, :upright?
      assert_equal [5, nil, nil], [result.rotated, result.orientation, result.not_rotated]
      assert_equal "image/jpeg", result.content_type
      assert_equal File.size(out), result.bytes
      assert_includes result.removed.map { |r| r[:name] }, "APP1 Exif"
    end
  end

  def test_strip_names_each_reason_a_rotation_was_not_made
    in_tmpdir do |dir|
      cut = tagged_photo(5)
      cases = {
        # A quarter turn would move photo.jpg's 150-px edge.
        unaligned_edges: ["unaligned.jpg", tagged_photo(6), {}],
        # Cut inside the scan: rotating would fill the rest with grey.
        corrupt: ["cut.jpg", cut[0, cut.bytesize * 2 / 3], {}],
        over_limit: ["big.jpg", tagged_photo(5), {"OXIMG_MAX_SRC_PIXELS" => 1000}],
        not_jpeg: ["tagged.png", tagged_png(6), {}]
      }
      assert_equal Oximg::Stripped::NOT_ROTATED_CODES, cases.keys
      cases.each do |code, (name, bytes, env)|
        source = File.join(dir, name)
        File.binwrite(source, bytes)
        result = Oximg.strip(source, File.join(dir, "out-#{name}"), auto_rotate: true, env: env)
        refute_predicate result, :rotated?, name
        refute_predicate result, :upright?, name
        assert_operator result.orientation, :>, 1, name
        assert_equal code, result.not_rotated.code, name
        refute_empty result.not_rotated.message, name
        assert_equal result.orientation, Oximg.probe(result)[:orientation], name
      end
    end
  end

  # Without auto_rotate nothing was refused: the tag is simply kept.
  def test_strip_without_auto_rotate_reports_the_kept_tag
    in_tmpdir do |dir|
      source = File.join(dir, "in.jpg")
      File.binwrite(source, tagged_photo(5))
      result = Oximg.strip(source, File.join(dir, "out.jpg"))
      assert_equal [5, nil, nil], [result.orientation, result.rotated, result.not_rotated]
    end
  end

  # The result stands in for the path strip returned before #176.
  def test_strip_result_is_still_the_destination_path
    in_tmpdir do |dir|
      out = File.join(dir, "out.webp")
      result = Oximg.strip(fixture("photo.webp"), out)
      assert_equal out, result
      assert_equal result, out
      assert_equal out, result.to_s
      assert_equal out, result.to_path
      assert_equal File.size(out), File.size(result)
      assert_equal File.join(out, "x"), File.join(result, "x")
      assert_equal out, Pathname(result).to_s
      assert_equal File.binread(out), File.binread(result)
      assert_predicate result, :frozen?
    end
  end

  # An oximg older than 0.20 has no --json and refuses it at parse
  # time. strip runs the strip it knows, once remembered, and reads the
  # summary line every release since 0.18 prints: the orientation and
  # whether it was rotated are known, the reason has no code (:unknown).
  def test_strip_falls_back_for_an_oximg_without_json
    in_tmpdir do |dir|
      log = legacy_oximg(dir)
      source = File.join(dir, "in.jpg")
      File.binwrite(source, tagged_photo(6))
      out = File.join(dir, "out.jpg")
      2.times do
        result = Oximg.strip(source, out, auto_rotate: true)
        assert_equal out, result
        assert_equal 6, result.orientation
        refute_predicate result, :rotated?
        assert_equal :unknown, result.not_rotated.code
        assert_match(/16x16/, result.not_rotated.message)
        assert_equal File.size(out), result.bytes
        assert_equal "image/jpeg", result.content_type
      end
      File.binwrite(source, tagged_photo(5))
      result = Oximg.strip(source, out, auto_rotate: true)
      assert_equal [5, nil, nil], [result.rotated, result.orientation, result.not_rotated]
      strips = File.readlines(log).grep(/\Astrip /)
      assert_equal 4, strips.size, "one refused --json, then three plain strips"
      assert_equal 1, strips.count { |l| l.include?("--json") }
    end
  end

  # PR #179 review: the fallback must not depend on probe. Probe stops
  # looking for the orientation after 1 MiB of metadata; strip does not,
  # so a tag behind 1.1 MiB of comments is still rotated, and reported.
  def test_strip_fallback_sees_an_orientation_probe_does_not
    in_tmpdir do |dir|
      legacy_oximg(dir)
      comment = [0xFF, 0xFE, 65_535].pack("CCn") + ("c" * 65_533)
      photo = tagged_photo(5)
      source = File.join(dir, "in.jpg")
      File.binwrite(source, photo[0, 2] + (comment * 17) + photo[2..])
      result = Oximg.strip(source, File.join(dir, "out.jpg"), auto_rotate: true)
      assert_equal [5, nil, nil], [result.rotated, result.orientation, result.not_rotated]
    end
  end

  # PR #179 review: nor on a header libjpeg can read. Strip copies a
  # lossless (SOF3) JPEG it cannot rotate; the fallback reports that
  # rather than raising after the destination was written.
  def test_strip_fallback_takes_a_jpeg_libjpeg_cannot_read
    in_tmpdir do |dir|
      legacy_oximg(dir)
      photo = tagged_photo(6)
      sof = photo.index("\xFF\xC0".b)
      photo.setbyte(sof + 1, 0xC3)
      source = File.join(dir, "in.jpg")
      File.binwrite(source, photo)
      out = File.join(dir, "out.jpg")
      assert_equal 6, Oximg.strip(source, out).orientation
      result = Oximg.strip(source, out, auto_rotate: true)
      assert_equal [nil, 6], [result.rotated, result.orientation]
      assert_equal :unknown, result.not_rotated.code
    end
  end

  # An executable that runs the real one but refuses --json, as every
  # oximg before 0.20 does. Returns the file each call's argv is logged to.
  def legacy_oximg(dir)
    fake = File.join(dir, "oximg")
    log = File.join(dir, "calls")
    File.write(fake, <<~SH)
      #!/bin/sh
      echo "$*" >> '#{log}'
      for a in "$@"; do
        if [ "$a" = --json ]; then
          echo 'oximg: unknown option "--json" (try --help)' >&2
          exit 2
        fi
      done
      exec '#{executable}' "$@"
    SH
    File.chmod(0o755, fake)
    Oximg.executable = fake
    log
  end

  def test_strip_refuses_to_drop_a_cmyk_profile
    in_tmpdir do |dir|
      error = assert_raises(Oximg::ProcessingError) do
        Oximg.strip(fixture("cmyk_icc.jpg"), File.join(dir, "out.jpg"), icc: :strip)
      end
      assert_match(/CMYK/, error.message)
      assert_equal 1, error.status
    end
  end

  # Without the probe library, an IO reaches the executable through a
  # tempfile, and the answer is the path's.
  def test_probe_reads_an_io_through_the_executable
    refute Oximg.in_process_probe?, "this suite drives the executable; NativeTest drives the library"
    probed = Oximg.probe(StringIO.new(File.binread(fixture("photo.jpg"))))
    assert_equal Oximg.probe(fixture("photo.jpg")), probed
  end

  # The same IO the library takes: one that answers #read(n) and no
  # more (IO.copy_stream would pass it a buffer too).
  def test_probe_reads_a_read_n_only_io_through_the_executable
    source = StringIO.new(File.binread(fixture("photo.jpg")))
    io = Object.new
    io.define_singleton_method(:read) { |n| source.read(n) }
    assert_equal Oximg.probe(fixture("photo.jpg")), Oximg.probe(io)
  end

  # Without the library an open File is still what it holds, not what
  # its name leads to by now: the executable reads the name only while
  # it is the same file, and a copy made with positioned reads
  # otherwise. The position is untouched either way.
  def test_probe_reads_an_open_file_through_the_executable
    want = Oximg.probe(fixture("rgb.png"))
    in_tmpdir do |dir|
      path = File.join(dir, "x.png")
      File.binwrite(path, File.binread(fixture("rgb.png")))
      File.open(path, "rb") do |file|
        file.read(100)
        assert_equal want, Oximg.probe(file), "same file"
        File.binwrite(File.join(dir, "new"), File.binread(fixture("photo.jpg")))
        File.rename(File.join(dir, "new"), path)
        assert_equal want, Oximg.probe(file), "name replaced"
        assert_equal 100, file.pos
      end
    end
  end

  # A File made from a descriptor has no name; without the library it
  # is copied with positioned reads.
  def test_probe_reads_a_nameless_file_through_the_executable
    file = File.for_fd(IO.sysopen(fixture("rgb.png"), "rb"))
    assert_nil file.path
    assert_equal Oximg.probe(fixture("rgb.png")), Oximg.probe(file)
  ensure
    file&.close
  end

  # An object that names its file only through #to_path.
  def test_probe_takes_a_to_path_object
    named = Object.new
    path = fixture("photo.jpg")
    named.define_singleton_method(:to_path) { path }
    assert_equal Oximg.probe(path), Oximg.probe(named)
  end

  # photo.jpg with an APP1 Exif (big-endian TIFF, one IFD entry:
  # Orientation = 6) and an APP2 ICC_PROFILE (one chunk of opaque
  # bytes; pass-through never parses it) right after SOI.
  def tagged_photo(orientation = 6)
    tiff = ["MM", 42, 8, 1, 0x0112, 3, 1, orientation, 0, 0].pack("a2nNnnnNnnN")
    segment = ->(marker, body) { [0xFF, marker, body.bytesize + 2].pack("CCn") + body }
    jpeg = File.binread(fixture("photo.jpg"))
    jpeg[0, 2] + segment.call(0xE1, "Exif\0\0".b + tiff) +
      segment.call(0xE2, "ICC_PROFILE\0".b + [1, 1].pack("CC") + ("\x5A".b * 600)) + jpeg[2..]
  end

  # rgb.png with an eXIf chunk (orientation +o+) right after IHDR,
  # where browsers and oximg read it.
  def tagged_png(orientation)
    png = File.binread(fixture("rgb.png"))
    tiff = ["MM", 42, 8, 1, 0x0112, 3, 1, orientation, 0, 0].pack("a2nNnnnNnnN")
    chunk = [tiff.bytesize].pack("N") + "eXIf".b + tiff + [Zlib.crc32("eXIf".b + tiff)].pack("N")
    ihdr_end = 8 + 4 + 4 + 13 + 4
    png[0, ihdr_end] + chunk + png[ihdr_end..]
  end

  # The binary already names what it refused; the gem must surface that
  # rather than a bare exit status.
  def test_surfaces_the_binarys_own_error
    in_tmpdir do |dir|
      error = assert_raises(Oximg::ProcessingError) do
        Oximg.resize(File.join(dir, "missing.jpg"), File.join(dir, "out.jpg"), width: 100)
      end
      assert_match(/missing\.jpg/, error.message)
      refute_nil error.status
    end
  end
end
