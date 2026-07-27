#!/usr/bin/env perl

use strict;
use warnings;

use Fcntl qw(O_CREAT O_RDWR O_TRUNC O_WRONLY);
use File::Path qw(make_path);

sub usage {
    die "usage: $0 REPORT_DESCRIPTOR HIDRAW OUTPUT_DIR\n";
}

sub read_file {
    my ($path) = @_;
    open my $fh, '<:raw', $path or die "cannot read $path: $!\n";
    local $/;
    my $data = <$fh>;
    close $fh;
    return $data;
}

sub write_file {
    my ($path, $data) = @_;
    sysopen my $fh, $path, O_CREAT | O_TRUNC | O_WRONLY, 0600
        or die "cannot write $path: $!\n";
    binmode $fh;
    print {$fh} $data or die "cannot write $path: $!\n";
    close $fh or die "cannot close $path: $!\n";
}

sub unsigned_le {
    my ($bytes) = @_;
    my $value = 0;
    for my $index (0 .. length($bytes) - 1) {
        $value |= ord(substr($bytes, $index, 1)) << (8 * $index);
    }
    return $value;
}

sub feature_lengths {
    my ($descriptor) = @_;
    my %global = (report_size => 0, report_count => 0, report_id => 0);
    my @stack;
    my %bits;
    my $offset = 0;

    while ($offset < length($descriptor)) {
        my $prefix = ord(substr($descriptor, $offset++, 1));
        if ($prefix == 0xFE) {
            die "truncated long HID item\n" if $offset + 2 > length($descriptor);
            my $length = ord(substr($descriptor, $offset, 1));
            $offset += 2; # length and long-item tag
            die "truncated long HID item payload\n"
                if $offset + $length > length($descriptor);
            $offset += $length;
            next;
        }

        my $size_code = $prefix & 0x03;
        my $size = $size_code == 3 ? 4 : $size_code;
        my $type = ($prefix >> 2) & 0x03;
        my $tag = ($prefix >> 4) & 0x0F;
        die "truncated HID item\n" if $offset + $size > length($descriptor);
        my $value = unsigned_le(substr($descriptor, $offset, $size));
        $offset += $size;

        if ($type == 1) { # Global item
            if ($tag == 7) {
                $global{report_size} = $value;
            } elsif ($tag == 8) {
                $global{report_id} = $value;
            } elsif ($tag == 9) {
                $global{report_count} = $value;
            } elsif ($tag == 10) {
                push @stack, { %global };
            } elsif ($tag == 11) {
                die "HID global stack underflow\n" unless @stack;
                %global = %{ pop @stack };
            }
        } elsif ($type == 0 && $tag == 11) { # Feature main item
            my $id = $global{report_id};
            $bits{$id} += $global{report_size} * $global{report_count};
        }
    }

    my %lengths;
    for my $id (keys %bits) {
        my $payload = int(($bits{$id} + 7) / 8);
        $lengths{$id} = $payload + ($id == 0 ? 0 : 1);
    }
    return %lengths;
}

@ARGV == 3 or usage();
my ($descriptor_path, $hidraw_path, $output_dir) = @ARGV;
umask 0077;
make_path($output_dir, { mode => 0700 });

my $descriptor = read_file($descriptor_path);
my %lengths = feature_lengths($descriptor);

open my $declared, '>', "$output_dir/declared-features.tsv"
    or die "cannot write declared features: $!\n";
print {$declared} "report_id\tlength\n";
for my $id (sort { $a <=> $b } keys %lengths) {
    printf {$declared} "0x%02X\t%d\n", $id, $lengths{$id};
}
close $declared;

open my $results, '>', "$output_dir/read-results.tsv"
    or die "cannot write feature results: $!\n";
print {$results} "report_id\tlength\tstatus\terrno\tdetail\n";

for my $id (sort { $a <=> $b } keys %lengths) {
    my $length = $lengths{$id};
    my ($status, $errno, $detail) = ('error', 0, 'unknown error');
    my $report;

    my $ok = eval {
        sysopen my $fh, $hidraw_path, O_RDWR
            or die "open failed: $!";
        my $buffer = pack('C', $id) . ("\0" x ($length - 1));
        my $request = (3 << 30) | ($length << 16) | (ord('H') << 8) | 0x07;

        local $SIG{ALRM} = sub { die "request timed out" };
        alarm 5;
        my $ret = ioctl($fh, $request, $buffer);
        my $saved_errno = 0 + $!;
        my $saved_error = "$!";
        alarm 0;
        close $fh;

        if (!defined $ret) {
            $errno = $saved_errno;
            die "ioctl failed: $saved_error";
        }
        $report = substr($buffer, 0, $length);
        die sprintf('wrong report id 0x%02X', ord(substr($report, 0, 1)))
            if $id != 0 && ord(substr($report, 0, 1)) != $id;
        1;
    };

    if ($ok) {
        $status = 'ok';
        $errno = 0;
        $detail = unpack('H*', $report);
        my $name = sprintf('report-%02x', $id);
        write_file("$output_dir/$name.bin", $report);
        write_file("$output_dir/$name.hex", "$detail\n");
    } else {
        alarm 0;
        $detail = $@ || 'unknown error';
        $detail =~ s/[\r\n\t]+/ /g;
        $detail =~ s/\s+$//;
    }

    printf {$results} "0x%02X\t%d\t%s\t%d\t%s\n",
        $id, $length, $status, $errno, $detail;
    select undef, undef, undef, 0.05;
}

close $results;
