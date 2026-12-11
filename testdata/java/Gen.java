import java.io.*;
import java.util.*;

public class Gen {
    public static void main(String[] a) throws Exception {
        Random r = new Random(20261211L);
        try (PrintWriter d = new PrintWriter(new FileWriter(a[0])); PrintWriter f = new PrintWriter(new FileWriter(a[1]))) {
            List<Double> ds = new ArrayList<>();
            double[] fixed = {0.0, -0.0, 1.0, -1.0, 0.1, 0.001, 9.99E-4, 1.0E-3, 1.0E7, 9999999.0, 1.0E23, 4.9E-324, Double.MIN_NORMAL,
                Double.MAX_VALUE, Double.NaN, Double.POSITIVE_INFINITY, Double.NEGATIVE_INFINITY, 2.0E-5, 123456789012345680.0, 0.30000000000000004,
                100.0, 1234567.0, 12345678.0, 1.5, 2.5, 3.14, 1e-5, 5e-324, 2e22, 9e15, 9007199254740993.0, 1e16, 1e21, 1e22};
            for (double x : fixed) ds.add(x);
            for (int e = -1074; e <= 1023; e += 7) ds.add(Math.scalb(1.0, e));          // powers of two: asymmetric rounding intervals
            for (int e = -323; e <= 308; e += 3) for (int m = 1; m <= 9; m += 2) ds.add(Double.parseDouble(m + "e" + e));   // one-digit decimals
            for (int i = 0; i < 2500; i++) ds.add(Double.longBitsToDouble(r.nextLong()));
            for (int i = 0; i < 800; i++) ds.add(r.nextDouble() * Math.pow(10, r.nextInt(30) - 15));
            for (int i = 0; i < 400; i++) ds.add((double) r.nextInt(100000) / (1 << r.nextInt(12)));
            for (double x : ds) d.println(Long.toHexString(Double.doubleToRawLongBits(x)) + " " + Double.toString(x));

            List<Float> fs = new ArrayList<>();
            float[] ffixed = {0.0f, -0.0f, 1.0f, 0.1f, 0.001f, 1.0E-4f, 1.0E7f, 9999999.0f, 1.4E-45f, Float.MIN_NORMAL, Float.MAX_VALUE, Float.NaN,
                Float.POSITIVE_INFINITY, Float.NEGATIVE_INFINITY, 3.1415927f, 1234567.0f, 12345678f, 16777216f, 1.0E10f, 2.5f, 1e-5f, 3e-45f};
            for (float x : ffixed) fs.add(x);
            for (int e = -149; e <= 127; e += 3) fs.add(Math.scalb(1.0f, e));
            for (int e = -44; e <= 38; e += 2) for (int m = 1; m <= 9; m += 2) fs.add(Float.parseFloat(m + "e" + e));
            for (int i = 0; i < 2500; i++) fs.add(Float.intBitsToFloat(r.nextInt()));
            for (int i = 0; i < 800; i++) fs.add((float) (r.nextDouble() * Math.pow(10, r.nextInt(20) - 10)));
            for (float x : fs) f.println(Integer.toHexString(Float.floatToRawIntBits(x)) + " " + Float.toString(x));
        }
    }
}
