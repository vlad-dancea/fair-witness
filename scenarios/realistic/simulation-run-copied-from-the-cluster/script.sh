# The researcher copies the run with scp over the university's network at about 2.5 GB a second.
# The parameter file comes first. Each NetCDF output starts like a NetCDF-4 file, which is an HDF5
# file, and grows to its size without taking up the disk.
run=simulations/run-07-greened
mkdir "$run"
cat > "$run/run-07-greened_p3d" <<'NML'
&initialization_parameters
    nx = 511, ny = 511, nz = 96,
    dx = 2.0, dy = 2.0, dz = 2.0,
    origin_date_time = '2025-07-14 04:00:00 +02',
    initializing_actions = 'read_from_file',
    topography = 'read_from_file',
    longitude = 16.3098, latitude = 48.2043,
/

&runtime_parameters
    end_time = 86400.0,
    dt_data_output = 3600.0,
    dt_data_output_av = 3600.0,
    averaging_interval = 3600.0,
    data_output = 'theta', 'theta_av', 'u', 'v', 'w', 'q', 'rh_av', 'tsurf*_xy_av',
    netcdf_data_format = 5,
/

&land_surface_parameters
    surface_type = 'netcdf',
/

&plant_canopy_parameters
    canopy_mode = 'read_from_file_3d',
/

&radiation_parameters
    radiation_scheme = 'rrtmg',
    dt_radiation = 60.0,
/

&urban_surface_parameters
    usm_wall_mod = .TRUE.,
    green_roofs = 'run-07: roofs of 10th, 15th, 16th and 20th district greened, extensive, 12 cm substrate',
/
NML
sleep 0.5
for output in "3d.000:46317568000" "av_xy.000:3098542080"; do
  file="$run/run-07-greened_${output%%:*}.nc"
  size=${output##*:}
  printf '\211HDF\r\n\032\n\002\010\010\000\000\000\000\000' > "$file"
  for step in $(seq 1 $((size / 2500000000 + 1))); do
    truncate -s $((size * step / (size / 2500000000 + 1))) "$file"
    sleep 1
  done
done
wait_for_verdict
