"""
This is a simple CLI program to generate images in the format
simple_image_viewer expects. (sequence of RGBAX bytes, where X is 0 for continuing the row
or 1 to end the row.)

It expects Pillow and numpy to be present.
"""
import sys
import random
import string
import argparse
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFont

POINT_TO_PIXEL_HEIGHT = 96/72
POINT_TO_PIXEL_WIDTH = 0.75  # depends on font, this is just an estimate

def make_random(width, height, alpha):
    image = np.random.randint(0, 256, (height, width, 5), dtype=np.uint8)
    image[:, :, 3] = alpha
    image[:, :, 4] = 0
    image[:, -1, 4] = 1
    return image

def make_random_text(width, height, textsize_pt, textr, textg, textb):
    bkgr = 255-textr
    bkgg = 255-textg
    bkgb = 255-textb

    img = Image.new("RGB", (width, height), color=(bkgr, bkgg, bkgb))
    draw = ImageDraw.Draw(img)
    textsize_pxy = int(textsize_pt * POINT_TO_PIXEL_HEIGHT)
    textsize_pxx = int(textsize_pt * POINT_TO_PIXEL_WIDTH)
    font = ImageFont.load_default(size=textsize_pt)

    for i in range(height//textsize_pxy + 1):
        for j in range(width//textsize_pxx +1): # pack the horizontal in tighter at roughly the point width
            char = random.choice(string.ascii_letters + string.digits)
            draw.text((j*textsize_pxx, i*textsize_pxy), str(char), font=font, fill=(textr, textg, textb))

    return img


def pil_image_to_array(img, alpha):
    if 'A' in img.mode:
        alpha = None
    elif alpha is None:
        alpha = 255
    else:
        alpha = alpha

    imarr = np.array(img.convert("RGBA"))
    if alpha is not None:
        imarr[:, :, 3] = alpha
    imarr = np.pad(imarr, pad_width=((0, 0), (0, 0), (0, 1)), constant_values=0)
    imarr[:, -1, 4] = 1

    return imarr

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='Generate images for simple_image_viewer and send to stdout. Loads from a file if provided, otherwise random pixels.', add_help=False)
    parser.add_argument("-i", "--input", type=Path, help="Input file path", default=None)
    parser.add_argument('-w', '--width', type=int, help='Width of the image', default=None)
    parser.add_argument('-h', '--height', type=int, help='Height of the image', default=None)
    parser.add_argument('-t', '--text', type=str, help='Make random text. Must provide "textsize,textR,textG,textB" to specify how to draw the text.', default=None)
    parser.add_argument("-a", "--alpha", type=float, help="Alpha value for the image if it is randomly generated", default=None)

    parser.add_argument(
    "--help",
    action="help",
    default=argparse.SUPPRESS,
    help="show this help message and exit",
)
    args = parser.parse_args()


    if args.input is None:
        # generate image
        if args.alpha is None:
            alpha = 255
        else:
            alpha = int(max(0, min(args.alpha*255, 255)))

        if args.width is None or args.height is None:
            print("must provide both width and height for random image")
            sys.exit(1)
        width = args.width
        height = args.height

        if args.text is None:
            # random pixels
            imarr = make_random(width, height, alpha)
        else:
            textsize, textR, textG, textB = map(int, args.text.split(','))
            # random text
            img = make_random_text(width, height, textsize, textR, textG, textB)
            imarr = pil_image_to_array(img, args.alpha)

    else:
        if args.alpha is not None or args.width is not None or args.height is not None or args.text is not None:
            print("cannot give alpha, width, height, or text when input file is provided")
            sys.exit(1)

        imarr = pil_image_to_array(Image.open(args.input), args.alpha)

    databytes = imarr.ravel().tobytes()
    sys.stdout.buffer.write(databytes)
    sys.stdout.flush()