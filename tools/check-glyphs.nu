# Run "nu -n tools/check-glyphs.nu" inside a terminal, or use --hold in a fresh window.
def main [--hold] {
    print 'ASCII      A/\B   /\    \/'
    print 'CJK first  A日本語B  ┌────┐   END'
    print 'Box first  ┌────┐    A日本語B END'
    print 'Adjacent   /日\本/語\┌─┐END'
    print 'Segments   ╭──╮ │ ├──┤ │ ╰──╯'
    if $hold { sleep 20sec }
}
